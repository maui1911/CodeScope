//! The API-key gateway of a wake on a backend `host.json` puts on an API key
//! ([agent-backends.md §2.2](../../docs/bots/agent-backends.md)): the key never enters the
//! sandbox. The CLI there talks plain HTTP to `127.0.0.1:8081`, which the relay carries to this
//! socket, with a token that is good for this wake only; the gateway checks it, puts the key in
//! its place and sends the request on to the Anthropic API over TLS. One request per connection.

use std::time::Duration;

use anyhow::{Context, Result, bail};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// The gateway socket's name in the wake's folder.
pub const SOCKET_NAME: &str = "gateway.sock";

/// Where the CLI finds the gateway inside the sandbox.
pub const ADDRESS: &str = "127.0.0.1:8081";

/// [`ADDRESS`] as `ANTHROPIC_BASE_URL` takes it.
pub const URL: &str = "http://127.0.0.1:8081";

/// Where the gateway sends requests on.
pub const UPSTREAM: &str = "https://api.anthropic.com";

/// The longest request head the gateway reads.
const HEAD_MAX: usize = 16 * 1024;

/// The largest request body the gateway reads.
const BODY_MAX: usize = 32 << 20;

/// How long the CLI may take to send its request.
const WITHIN: Duration = Duration::from_secs(30);

/// How long one request may run upstream, a long streamed answer included.
const PATIENCE: Duration = Duration::from_secs(15 * 60);

/// Headers that are the connection's, not the request's, and those the gateway sets itself.
const DROPPED: [&str; 12] = [
    "authorization",
    "x-api-key",
    "host",
    "connection",
    "keep-alive",
    "proxy-authorization",
    "proxy-connection",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
    "content-length",
];

/// What one wake's gateway holds.
#[derive(Clone)]
pub struct Keys {
    /// The token the CLI sends, good for this wake only.
    pub token: String,
    /// The API key the gateway sends on in its place.
    pub key: String,
    /// Where requests go on to: [`UPSTREAM`] outside tests.
    pub upstream: String,
}

/// A request as the CLI sent it.
#[derive(Debug, PartialEq)]
struct Request {
    method: String,
    path: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

fn same(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0, |d, (x, y)| d | (x ^ y)) == 0
}

/// The request's head, its headers and body, once it checks out: a `/v1/` path, the wake's
/// token, and a body of a length the head names.
async fn read_request(stream: &mut (impl AsyncRead + Unpin), token: &str) -> Result<Request, u16> {
    let mut bytes = Vec::new();
    let end = loop {
        let mut chunk = [0; 4096];
        let read = stream.read(&mut chunk).await.map_err(|_| 400u16)?;
        if read == 0 {
            return Err(400);
        }
        bytes.extend_from_slice(&chunk[..read]);
        if let Some(at) = bytes.windows(4).position(|w| w == b"\r\n\r\n") {
            break at;
        }
        if bytes.len() > HEAD_MAX {
            return Err(431);
        }
    };
    let head = std::str::from_utf8(&bytes[..end]).map_err(|_| 400u16)?;
    let mut lines = head.split("\r\n");
    let mut first = lines.next().unwrap_or_default().split(' ');
    let (Some(method), Some(path), Some(version), None) =
        (first.next(), first.next(), first.next(), first.next())
    else {
        return Err(400);
    };
    if !version.starts_with("HTTP/1.") || !matches!(method, "GET" | "POST") {
        return Err(405);
    }
    if !path.starts_with("/v1/") || path.contains("..") {
        return Err(404);
    }
    let mut headers = Vec::new();
    for line in lines {
        let (name, value) = line.split_once(':').ok_or(400u16)?;
        headers.push((name.trim().to_ascii_lowercase(), value.trim().to_string()));
    }
    let header = |name: &str| headers.iter().find(|(n, _)| n == name).map(|(_, v)| v.as_str());
    let bearer = header("authorization").and_then(|v| v.strip_prefix("Bearer "));
    let sent = bearer.or(header("x-api-key")).unwrap_or_default();
    if !same(sent, token) {
        return Err(401);
    }
    if header("transfer-encoding").is_some() {
        return Err(411);
    }
    let length: usize = match header("content-length") {
        Some(length) => length.parse().map_err(|_| 400u16)?,
        None => 0,
    };
    if length > BODY_MAX {
        return Err(413);
    }
    let mut body = bytes[end + 4..].to_vec();
    if body.len() > length {
        return Err(400);
    }
    let mut rest = vec![0; length - body.len()];
    stream.read_exact(&mut rest).await.map_err(|_| 400u16)?;
    body.extend_from_slice(&rest);
    let (method, path) = (method.to_string(), path.to_string());
    Ok(Request { method, path, headers, body })
}

async fn refuse(stream: &mut (impl AsyncWrite + Unpin), code: u16) -> Result<()> {
    let reason = match code {
        401 => "Unauthorized",
        404 => "Not Found",
        405 => "Method Not Allowed",
        411 => "Length Required",
        413 => "Content Too Large",
        431 => "Request Header Fields Too Large",
        502 => "Bad Gateway",
        _ => "Bad Request",
    };
    let answer =
        format!("HTTP/1.1 {code} {reason}\r\ncontent-length: 0\r\nconnection: close\r\n\r\n");
    stream.write_all(answer.as_bytes()).await?;
    stream.shutdown().await?;
    Ok(())
}

/// Serves one connection: one request, sent on with the key, its answer streamed back.
pub async fn serve_one(
    mut stream: impl AsyncRead + AsyncWrite + Unpin,
    keys: &Keys,
    client: &reqwest::Client,
) -> Result<()> {
    let request = match tokio::time::timeout(WITHIN, read_request(&mut stream, &keys.token)).await
    {
        Ok(Ok(request)) => request,
        Ok(Err(code)) => return refuse(&mut stream, code).await,
        Err(_) => return Ok(()),
    };
    let url = format!("{}{}", keys.upstream.trim_end_matches('/'), request.path);
    let method = if request.method == "GET" { reqwest::Method::GET } else { reqwest::Method::POST };
    let mut sent = client.request(method, &url).header("x-api-key", &keys.key);
    for (name, value) in &request.headers {
        if !DROPPED.contains(&name.as_str()) {
            sent = sent.header(name, value);
        }
    }
    let mut answer = match sent.body(request.body).send().await {
        Ok(answer) => answer,
        Err(error) => {
            refuse(&mut stream, 502).await?;
            bail!("sending a request on to {url}: {}", error.without_url());
        }
    };
    let status = answer.status();
    let mut head = format!(
        "HTTP/1.1 {} {}\r\n",
        status.as_u16(),
        status.canonical_reason().unwrap_or("")
    );
    for (name, value) in answer.headers() {
        if DROPPED.contains(&name.as_str()) {
            continue;
        }
        let Ok(value) = value.to_str() else {
            continue;
        };
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str("connection: close\r\n\r\n");
    stream.write_all(head.as_bytes()).await?;
    while let Some(chunk) = answer.chunk().await.context("reading the answer")? {
        stream.write_all(&chunk).await?;
        stream.flush().await?;
    }
    stream.shutdown().await?;
    Ok(())
}

/// The client the gateway sends requests on with.
pub fn client() -> Result<reqwest::Client> {
    Ok(reqwest::Client::builder()
        .timeout(PATIENCE)
        .connect_timeout(Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::none())
        .build()?)
}

/// An open gateway socket; it closes when dropped.
#[cfg(unix)]
pub struct Gateway {
    task: tokio::task::JoinHandle<()>,
    path: std::path::PathBuf,
}

#[cfg(unix)]
impl Drop for Gateway {
    fn drop(&mut self) {
        self.task.abort();
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Opens the gateway of one wake at `path`.
#[cfg(unix)]
pub fn open(path: &std::path::Path, keys: Keys) -> Result<Gateway> {
    match std::fs::remove_file(path) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
            return Err(error).with_context(|| format!("clearing {}", path.display()));
        }
        _ => {}
    }
    let listener = tokio::net::UnixListener::bind(path)
        .with_context(|| format!("opening {}", path.display()))?;
    let client = client()?;
    let keys = std::sync::Arc::new(keys);
    let task = tokio::spawn(async move {
        let mut requests = tokio::task::JoinSet::new();
        loop {
            tokio::select! {
                accepted = listener.accept() => match accepted {
                    Ok((stream, _)) => {
                        let (keys, client) = (keys.clone(), client.clone());
                        requests.spawn(async move {
                            if let Err(error) = serve_one(stream, &keys, &client).await {
                                eprintln!("codescope-bots: the API gateway: {error:#}");
                            }
                        });
                    }
                    Err(error) => {
                        eprintln!("codescope-bots: the API gateway cannot take a request: {error}");
                        tokio::time::sleep(Duration::from_millis(500)).await;
                    }
                },
                Some(_) = requests.join_next(), if !requests.is_empty() => {}
            }
        }
    });
    Ok(Gateway { task, path: path.to_path_buf() })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An upstream that answers one request with `body` and hands back what it heard.
    async fn upstream(body: &'static str) -> (String, tokio::task::JoinHandle<String>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let heard = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            let mut chunk = [0; 4096];
            loop {
                let read = socket.read(&mut chunk).await.unwrap();
                request.extend_from_slice(&chunk[..read]);
                let text = String::from_utf8_lossy(&request);
                if read == 0 || (text.contains("\r\n\r\n") && text.ends_with("}")) {
                    break;
                }
            }
            let answer = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nrequest-id: r_1\r\n\
                 transfer-encoding: chunked\r\n\r\n{:x}\r\n{body}\r\n0\r\n\r\n",
                body.len()
            );
            socket.write_all(answer.as_bytes()).await.unwrap();
            String::from_utf8_lossy(&request).into_owned()
        });
        (url, heard)
    }

    async fn ask(keys: &Keys, request: String) -> String {
        let (mut inside, gateway) = tokio::io::duplex(1 << 16);
        let (keys, client) = (keys.clone(), client().unwrap());
        let served = tokio::spawn(async move { serve_one(gateway, &keys, &client).await });
        inside.write_all(request.as_bytes()).await.unwrap();
        let mut answer = String::new();
        inside.read_to_string(&mut answer).await.unwrap();
        let _ = served.await.unwrap();
        answer
    }

    fn post(token: &str, body: &str) -> String {
        format!(
            "POST /v1/messages?beta=true HTTP/1.1\r\nHost: 127.0.0.1:8081\r\n\
             Authorization: Bearer {token}\r\nanthropic-version: 2023-06-01\r\n\
             Content-Length: {}\r\nConnection: keep-alive\r\n\r\n{body}",
            body.len()
        )
    }

    #[tokio::test]
    async fn the_gateway_sends_a_request_on_with_the_key_in_place_of_the_wakes_token() {
        let (url, heard) = upstream("event: message_stop").await;
        let keys = Keys {
            token: "wake-token".into(),
            key: "sk-ant-api-test".into(),
            upstream: url,
        };
        let answer = ask(&keys, post("wake-token", r#"{"model":"m"}"#)).await;
        assert!(answer.starts_with("HTTP/1.1 200 OK\r\n"), "{answer}");
        assert!(answer.contains("request-id: r_1\r\n"), "{answer}");
        assert!(answer.contains("connection: close\r\n"), "{answer}");
        assert!(!answer.contains("transfer-encoding"), "{answer}");
        assert!(answer.ends_with("\r\n\r\nevent: message_stop"), "{answer}");
        let heard = heard.await.unwrap().to_lowercase();
        assert!(heard.starts_with("post /v1/messages?beta=true http/1.1\r\n"), "{heard}");
        assert!(heard.contains("x-api-key: sk-ant-api-test\r\n"), "{heard}");
        assert!(heard.contains("anthropic-version: 2023-06-01\r\n"), "{heard}");
        assert!(!heard.contains("wake-token"), "the wake's token stays in: {heard}");
        assert!(!heard.contains("authorization"), "{heard}");
        assert!(heard.ends_with(r#"{"model":"m"}"#), "{heard}");
    }

    #[tokio::test]
    async fn the_gateway_refuses_another_token_a_path_off_the_api_and_a_chunked_body() {
        let keys = Keys {
            token: "wake-token".into(),
            key: "sk-ant-api-test".into(),
            upstream: "http://127.0.0.1:9".into(),
        };
        let answer = ask(&keys, post("other", "{}")).await;
        assert!(answer.starts_with("HTTP/1.1 401 "), "{answer}");
        let answer = ask(&keys, post("wake-tokem", "{}")).await;
        assert!(answer.starts_with("HTTP/1.1 401 "), "{answer}");
        let off = post("wake-token", "{}").replace("/v1/messages", "/api/oauth/usage");
        assert!(ask(&keys, off).await.starts_with("HTTP/1.1 404 "));
        let up = post("wake-token", "{}").replace("/v1/messages", "/v1/../admin");
        assert!(ask(&keys, up).await.starts_with("HTTP/1.1 404 "));
        let chunked = "POST /v1/messages HTTP/1.1\r\nAuthorization: Bearer wake-token\r\n\
                       Transfer-Encoding: chunked\r\n\r\n0\r\n\r\n";
        assert!(ask(&keys, chunked.into()).await.starts_with("HTTP/1.1 411 "));
        let put = post("wake-token", "{}").replace("POST", "PUT");
        assert!(ask(&keys, put).await.starts_with("HTTP/1.1 405 "));
        let unreached = ask(&keys, post("wake-token", "{}")).await;
        assert!(unreached.starts_with("HTTP/1.1 502 "), "{unreached}");
    }
}
