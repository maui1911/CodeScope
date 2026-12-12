//! What runs in a wake's sandbox besides the agent. The sandbox has no network of its own: the
//! relay carries the agent's proxy connections to the host's egress socket, and `connect` does
//! the same for ssh. See `security.md` §5.

/// `codescope-bots` inside the sandbox: the hook, the MCP server, the relay and `connect`.
pub const BINARY: &str = "/usr/local/bin/codescope-bots";

/// Where the agent finds its HTTP proxy inside the sandbox.
pub const PROXY: &str = "127.0.0.1:8080";

/// [`PROXY`] as `HTTPS_PROXY` takes it.
pub const PROXY_URL: &str = "http://127.0.0.1:8080";

/// What the relay prints once it listens.
pub const READY: &str = "ready";

/// Starts the relay to `socket`, waits until it listens, then becomes `program` with `args`; it
/// returns only when that fails.
#[cfg(unix)]
pub fn start(socket: &std::path::Path, program: &str, args: &[&str]) -> anyhow::Error {
    use std::io::BufRead;
    use std::os::unix::process::CommandExt;

    let relay = std::env::current_exe().and_then(|me| {
        std::process::Command::new(me)
            .arg("relay")
            .arg("--socket")
            .arg(socket)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .spawn()
    });
    let mut relay = match relay {
        Ok(relay) => relay,
        Err(error) => return anyhow::anyhow!("starting the relay: {error}"),
    };
    let Some(out) = relay.stdout.take() else {
        return anyhow::anyhow!("the relay has no stdout");
    };
    let mut line = String::new();
    if std::io::BufReader::new(out).read_line(&mut line).is_err() || line.trim() != READY {
        return anyhow::anyhow!("the relay did not start: {:?}", relay.wait());
    }
    let error = std::process::Command::new(program).args(args).exec();
    anyhow::anyhow!("starting {program}: {error}")
}

/// Listens on [`PROXY`], says [`READY`] on stdout, and carries every connection over to
/// `socket`, until killed.
#[cfg(unix)]
pub fn relay(socket: &std::path::Path) -> anyhow::Result<()> {
    use anyhow::Context;
    use std::io::Write;

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let listener = tokio::net::TcpListener::bind(PROXY)
            .await
            .with_context(|| format!("listening on {PROXY}"))?;
        let mut out = std::io::stdout();
        writeln!(out, "{READY}")?;
        out.flush()?;
        relay_from(listener, socket.to_path_buf()).await;
        Ok(())
    })
}

/// Carries every connection `listener` takes over to `socket`.
#[cfg(unix)]
pub async fn relay_from(listener: tokio::net::TcpListener, socket: std::path::PathBuf) {
    loop {
        let Ok((mut inside, _)) = listener.accept().await else {
            continue;
        };
        let socket = socket.clone();
        tokio::spawn(async move {
            match tokio::net::UnixStream::connect(&socket).await {
                Ok(mut out) => {
                    let _ = tokio::io::copy_bidirectional(&mut inside, &mut out).await;
                }
                Err(error) => eprintln!("codescope-bots relay: {}: {error}", socket.display()),
            }
        });
    }
}

/// Opens a tunnel to `host` on `port` through `socket` and carries stdin and stdout over it,
/// as ssh's `ProxyCommand`.
#[cfg(unix)]
pub fn connect(host: &str, port: u16, socket: &std::path::Path) -> anyhow::Result<()> {
    use anyhow::{Context, bail};
    use std::io::{Read, Write};

    let mut stream = std::os::unix::net::UnixStream::connect(socket)
        .with_context(|| format!("connecting to {}", socket.display()))?;
    write!(
        stream,
        "CONNECT {host}:{port} HTTP/1.1\r\nHost: {host}:{port}\r\n\r\n"
    )?;
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        if head.len() >= crate::egress::HEAD_MAX || stream.read(&mut byte)? == 0 {
            bail!("the host's egress closed before it answered");
        }
        head.push(byte[0]);
    }
    let head = String::from_utf8_lossy(&head);
    let status = head.lines().next().unwrap_or_default();
    if status.split(' ').nth(1) != Some("200") {
        bail!("the host's egress refused {host}:{port}: {status}");
    }
    let mut to_host = stream.try_clone()?;
    let upstream = std::thread::spawn(move || {
        let _ = std::io::copy(&mut std::io::stdin(), &mut to_host);
        let _ = to_host.shutdown(std::net::Shutdown::Write);
    });
    std::io::copy(&mut stream, &mut std::io::stdout())?;
    drop(upstream);
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[tokio::test]
    async fn the_relay_carries_a_connection_to_the_socket_and_back() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("egress.sock");
        let host = tokio::net::UnixListener::bind(&socket).unwrap();
        tokio::spawn(async move {
            let (mut stream, _) = host.accept().await.unwrap();
            let mut asked = [0u8; 5];
            stream.read_exact(&mut asked).await.unwrap();
            stream.write_all(b"pong:").await.unwrap();
            stream.write_all(&asked).await.unwrap();
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(relay_from(listener, socket));
        let mut inside = tokio::net::TcpStream::connect(address).await.unwrap();
        inside.write_all(b"ping!").await.unwrap();
        let mut answer = [0u8; 10];
        inside.read_exact(&mut answer).await.unwrap();
        assert_eq!(&answer, b"pong:ping!");
    }
}
