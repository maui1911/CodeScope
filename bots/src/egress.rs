//! A wake's one way out of its sandbox: a `CONNECT` proxy on the wake's own socket,
//! `egress.sock`, that opens a tunnel only to the agent's API and to the hosts in the bot's
//! reach, by name, and resolves those names itself. See `security.md` §5.

use std::net::IpAddr;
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

/// The most connections one wake may hold on its egress socket at once; it drops the rest.
pub const TUNNELS: usize = 32;

/// How many refused tunnels of one wake the log holds one by one; it counts the rest.
pub const REFUSALS_LOGGED: u32 = 20;

/// Where one wake may open a tunnel to: host patterns, each with its one port.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Allowed {
    entries: Vec<(String, u16)>,
    local: bool,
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
        Allowed {
            entries,
            local: false,
        }
    }

    /// Whether a tunnel to `host` on `port` is allowed; `host` must be a lowercase name.
    pub fn allows(&self, host: &str, port: u16) -> bool {
        reads::is_host_name(host)
            && self
                .entries
                .iter()
                .any(|(pattern, allowed)| *allowed == port && reads::host_matches(pattern, host))
    }

    #[cfg(unix)]
    fn may_reach(&self, address: IpAddr) -> bool {
        self.local || is_remote(address)
    }
}

/// Whether `address` is another machine's: not this one, not link-local, not a placeholder, not
/// a group.
pub fn is_remote(address: IpAddr) -> bool {
    match address.to_canonical() {
        IpAddr::V4(v4) => {
            !(v4.is_loopback()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_multicast()
                || v4.is_broadcast())
        }
        IpAddr::V6(v6) => {
            !(v6.is_loopback()
                || v6.is_unicast_link_local()
                || v6.is_unspecified()
                || v6.is_multicast())
        }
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

/// An open egress socket; it closes when dropped, and then logs how many refusals went
/// unlogged.
#[cfg(unix)]
pub struct Egress {
    task: tokio::task::JoinHandle<()>,
    path: std::path::PathBuf,
    refusals: std::sync::Arc<Refusals>,
}

#[cfg(unix)]
impl Drop for Egress {
    fn drop(&mut self) {
        self.task.abort();
        let _ = std::fs::remove_file(&self.path);
        let unlogged = self.refusals.unlogged();
        if unlogged == 0 {
            return;
        }
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let (state, wake) = (self.refusals.state.clone(), self.refusals.wake);
        runtime.spawn(async move {
            let data = serde_json::json!({
                "wake": crate::store::wake_ref(wake), "count": unlogged
            });
            let now = state.now();
            let logged = state
                .db
                .write(move |tx| crate::store::log(tx, now, "wake.egress_refused_more", data))
                .await;
            if let Err(error) = logged {
                eprintln!("codescope-bots: logging the egress's refusals: {error:#}");
            }
        });
    }
}

#[cfg(unix)]
struct Refusals {
    state: crate::api::AppState,
    wake: i64,
    count: std::sync::atomic::AtomicU32,
}

#[cfg(unix)]
impl Refusals {
    async fn log(&self, host: &str, port: u16, why: &'static str) -> anyhow::Result<()> {
        let count = 1 + self
            .count
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if count > REFUSALS_LOGGED {
            return Ok(());
        }
        let data = serde_json::json!({
            "wake": crate::store::wake_ref(self.wake),
            "host": crate::reads::clip(host, 253),
            "port": port,
            "why": why,
        });
        let now = self.state.now();
        self.state
            .db
            .write(move |tx| crate::store::log(tx, now, "wake.egress_refused", data))
            .await?;
        Ok(())
    }

    fn unlogged(&self) -> u32 {
        let count = self.count.load(std::sync::atomic::Ordering::Relaxed);
        count.saturating_sub(REFUSALS_LOGGED)
    }
}

/// Opens the egress socket of `wake` at `path`, allowing what `allowed` allows; a refused
/// tunnel is logged as `wake.egress_refused`, up to [`REFUSALS_LOGGED`] of them.
#[cfg(unix)]
pub fn open(
    path: &std::path::Path,
    allowed: Allowed,
    state: crate::api::AppState,
    wake: i64,
) -> anyhow::Result<Egress> {
    use anyhow::Context;
    use std::sync::Arc;

    match std::fs::remove_file(path) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
            return Err(error).with_context(|| format!("clearing {}", path.display()));
        }
        _ => {}
    }
    let listener = tokio::net::UnixListener::bind(path)
        .with_context(|| format!("opening {}", path.display()))?;
    let allowed = Arc::new(allowed);
    let refusals = Arc::new(Refusals {
        state,
        wake,
        count: 0.into(),
    });
    let permits = Arc::new(tokio::sync::Semaphore::new(TUNNELS));
    let of_task = refusals.clone();
    let task = tokio::spawn(async move {
        let mut tunnels = tokio::task::JoinSet::new();
        loop {
            tokio::select! {
                accepted = listener.accept() => match accepted {
                    Ok((stream, _)) => {
                        let Ok(permit) = permits.clone().try_acquire_owned() else {
                            drop(stream);
                            continue;
                        };
                        let (allowed, refusals) = (allowed.clone(), of_task.clone());
                        tunnels.spawn(async move {
                            let _permit = permit;
                            if let Err(error) = tunnel(stream, &allowed, &refusals).await {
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
        refusals,
    })
}

#[cfg(unix)]
async fn tunnel(
    mut stream: tokio::net::UnixStream,
    allowed: &Allowed,
    refusals: &Refusals,
) -> anyhow::Result<()> {
    use tokio::io::AsyncWriteExt;
    const REFUSED: &[u8] = b"HTTP/1.1 403 Forbidden\r\n\r\n";
    const UNREACHED: &[u8] = b"HTTP/1.1 502 Bad Gateway\r\n\r\n";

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
        refusals.log(&host, port, "not in reach").await?;
        stream.write_all(REFUSED).await?;
        return Ok(());
    }
    let found = tokio::time::timeout(WITHIN, tokio::net::lookup_host((host.as_str(), port))).await;
    let Ok(Ok(found)) = found else {
        stream.write_all(UNREACHED).await?;
        return Ok(());
    };
    let found: Vec<std::net::SocketAddr> = found.collect();
    let remote: Vec<std::net::SocketAddr> = found
        .iter()
        .copied()
        .filter(|address| allowed.may_reach(address.ip()))
        .collect();
    if remote.is_empty() && !found.is_empty() {
        refusals
            .log(&host, port, "names this machine or its link")
            .await?;
        stream.write_all(REFUSED).await?;
        return Ok(());
    }
    let connected = tokio::time::timeout(WITHIN, tokio::net::TcpStream::connect(&remote[..])).await;
    let Ok(Ok(mut out)) = connected else {
        stream.write_all(UNREACHED).await?;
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
            bots: vec![],
            code: vec![],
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
    fn a_tunnel_goes_to_another_machine_only() {
        for remote in ["93.184.216.34", "10.0.0.5", "192.168.1.9", "2001:db8::1", "fd00::1"] {
            assert!(is_remote(remote.parse().unwrap()), "{remote}");
        }
        for local in [
            "127.0.0.1",
            "127.1.2.3",
            "0.0.0.0",
            "169.254.169.254",
            "224.0.0.1",
            "255.255.255.255",
            "::1",
            "::",
            "fe80::1",
            "ff02::1",
            "::ffff:127.0.0.1",
            "::ffff:169.254.169.254",
        ] {
            assert!(!is_remote(local.parse().unwrap()), "{local}");
        }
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
    fn state_in(dir: &std::path::Path) -> crate::api::AppState {
        let db = crate::db::Db::open(&dir.join("host.db")).unwrap();
        let root = dir.join("repo");
        std::fs::create_dir_all(&root).unwrap();
        crate::config::tests::write_repo(&root);
        let repo = crate::config::Repo::load(&root).unwrap();
        crate::api::AppState::new(db, repo, std::sync::Arc::new(|| 1_000))
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_wake_holds_no_more_connections_than_its_share() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(SOCKET_NAME);
        let _egress = open(&path, Allowed::default(), state_in(dir.path()), 9).unwrap();
        let mut held = Vec::new();
        for _ in 0..TUNNELS {
            held.push(tokio::net::UnixStream::connect(&path).await.unwrap());
        }
        let mut over = tokio::net::UnixStream::connect(&path).await.unwrap();
        let mut byte = [0u8; 1];
        let read = tokio::time::timeout(Duration::from_secs(5), over.read(&mut byte)).await;
        assert_eq!(read.expect("the connection past the share stayed open").unwrap(), 0);

        drop(held.pop());
        tokio::time::sleep(Duration::from_millis(100)).await;
        let mut next = tokio::net::UnixStream::connect(&path).await.unwrap();
        next.write_all(b"CONNECT example.org:443 HTTP/1.1\r\n\r\n")
            .await
            .unwrap();
        let mut answer = String::new();
        next.read_to_string(&mut answer).await.unwrap();
        assert_eq!(answer, "HTTP/1.1 403 Forbidden\r\n\r\n");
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
        let state = state_in(dir.path());
        let path = dir.path().join(SOCKET_NAME);
        let entries = vec![("localhost".to_string(), port)];
        let allowed = Allowed {
            entries: entries.clone(),
            local: true,
        };
        let egress = open(&path, allowed, state.clone(), 7).unwrap();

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
            serde_json::json!({ "wake": "w_7", "host": "example.org", "port": 443,
                                "why": "not in reach" })
        );
        drop(egress);

        let path = dir.path().join("strict.sock");
        let strict = Allowed {
            entries,
            local: false,
        };
        let egress = open(&path, strict, state.clone(), 8).unwrap();
        for _ in 0..REFUSALS_LOGGED + 3 {
            let mut stream = tokio::net::UnixStream::connect(&path).await.unwrap();
            stream.write_all(ask.as_bytes()).await.unwrap();
            let mut answer = String::new();
            stream.read_to_string(&mut answer).await.unwrap();
            assert_eq!(answer, "HTTP/1.1 403 Forbidden\r\n\r\n");
        }
        drop(egress);
        let logged = loop {
            let logged = state
                .db
                .read(|conn| crate::store::log_after(conn, 0, 100))
                .await
                .unwrap();
            if logged.iter().any(|e| e.kind == "wake.egress_refused_more") {
                break logged;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        };
        let of_8: Vec<_> = logged.iter().filter(|e| e.data["wake"] == "w_8").collect();
        assert_eq!(of_8.len() as u32, REFUSALS_LOGGED + 1);
        assert_eq!(of_8[0].data["why"], "names this machine or its link");
        assert_eq!(of_8.last().unwrap().data["count"], 3);
    }
}
