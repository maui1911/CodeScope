//! The host's change stream (`docs/bots/host-api.md` §4): a WebSocket read on the caller's
//! thread, where each read waits until the host says something or has been silent too long.

use std::io::ErrorKind;
use std::net::TcpStream;
use std::time::Duration;

use codescope_bots_proto::api::{Change, STREAM_SIGNED_OUT};
use reqwest::Url;
use tungstenite::client::IntoClientRequest as _;
use tungstenite::handshake::HandshakeError;
use tungstenite::http::HeaderValue;
use tungstenite::http::header::{AUTHORIZATION, LOCATION, USER_AGENT};
use tungstenite::protocol::frame::CloseFrame;
use tungstenite::protocol::WebSocketConfig;
use tungstenite::stream::MaybeTlsStream;
use tungstenite::{Error, Message, WebSocket};

use crate::bot_hosts::{
    ANSWER_MAX, BotHost, CONNECT_TIMEOUT, HostError, endpoint, refusal, unreadable,
};

/// How long the stream may stay silent before it counts as lost: the host pings every 30 s.
pub const SILENCE: Duration = Duration::from_secs(75);

/// An open stream of one host's changes.
pub struct Stream {
    socket: WebSocket<MaybeTlsStream<TcpStream>>,
    silence: Duration,
}

/// Opens the stream from now on: the host's first change is a `resync`. It connects straight to
/// the host, through no proxy.
pub fn open(host: &BotHost, app_version: &str) -> Result<Stream, HostError> {
    open_waiting(host, app_version, SILENCE)
}

fn open_waiting(host: &BotHost, app_version: &str, silence: Duration) -> Result<Stream, HostError> {
    let url = stream_url(host)?;
    let mut request =
        url.as_str().into_client_request().map_err(|err| HostError::Failed(err.to_string()))?;
    let header = |text: String| {
        HeaderValue::from_str(&text).map_err(|err| HostError::Failed(err.to_string()))
    };
    let headers = request.headers_mut();
    headers.insert(AUTHORIZATION, header(format!("Bearer {}", host.token.secret()))?);
    headers.insert(USER_AGENT, header(format!("CodeScope/{app_version}"))?);
    let tcp = connect(&url)?;
    let lost = |err: std::io::Error| HostError::Unreachable(err.to_string());
    tcp.set_read_timeout(Some(silence)).map_err(lost)?;
    tcp.set_write_timeout(Some(silence)).map_err(lost)?;
    let limit = usize::try_from(ANSWER_MAX).unwrap_or(usize::MAX);
    let config =
        WebSocketConfig::default().max_message_size(Some(limit)).max_frame_size(Some(limit));
    match tungstenite::client_tls_with_config(request, tcp, Some(config), None) {
        Ok((socket, _)) => Ok(Stream { socket, silence }),
        Err(HandshakeError::Failure(err)) => Err(failure(err, silence)),
        Err(HandshakeError::Interrupted(_)) => Err(silent(silence)),
    }
}

impl Stream {
    /// The next change; pings are answered on the way. An error ends the stream.
    pub fn read(&mut self) -> Result<Change, HostError> {
        loop {
            match self.socket.read().map_err(|err| failure(err, self.silence))? {
                Message::Text(text) => {
                    return serde_json::from_str(text.as_str()).map_err(unreadable);
                }
                Message::Close(frame) => return Err(closed(frame)),
                Message::Binary(_) | Message::Ping(_) | Message::Pong(_) | Message::Frame(_) => {}
            }
        }
    }
}

fn stream_url(host: &BotHost) -> Result<Url, HostError> {
    let mut url = endpoint(host, &["v1", "stream"])?;
    let scheme = if url.scheme() == "https" { "wss" } else { "ws" };
    url.set_scheme(scheme)
        .map_err(|()| HostError::Failed(format!("{} can't carry a stream.", host.url)))?;
    Ok(url)
}

fn connect(url: &Url) -> Result<TcpStream, HostError> {
    let addresses =
        url.socket_addrs(|| None).map_err(|err| HostError::Unreachable(err.to_string()))?;
    let mut refused = None;
    for address in addresses {
        match TcpStream::connect_timeout(&address, CONNECT_TIMEOUT) {
            Ok(tcp) => return Ok(tcp),
            Err(err) => refused = Some(err),
        }
    }
    Err(HostError::Unreachable(match refused {
        Some(err) => err.to_string(),
        None => format!("{} has no address.", url.host_str().unwrap_or_default()),
    }))
}

fn failure(err: Error, silence: Duration) -> HostError {
    match err {
        Error::Http(response) => {
            let location = response
                .headers()
                .get(LOCATION)
                .and_then(|value| value.to_str().ok())
                .map(str::to_string);
            refusal(response.status(), location, response.body().as_deref().unwrap_or_default())
        }
        Error::Io(err) if matches!(err.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
            silent(silence)
        }
        Error::Io(err) => HostError::Unreachable(err.to_string()),
        Error::Tls(err) => HostError::Unreachable(err.to_string()),
        Error::ConnectionClosed | Error::AlreadyClosed => {
            HostError::Unreachable("The host closed the stream.".to_string())
        }
        other => HostError::Failed(other.to_string()),
    }
}

fn silent(silence: Duration) -> HostError {
    HostError::Unreachable(format!("The host said nothing for {} s.", silence.as_secs()))
}

fn closed(frame: Option<CloseFrame>) -> HostError {
    match frame {
        Some(frame) if u16::from(frame.code) == STREAM_SIGNED_OUT => HostError::SignedOut,
        Some(frame) if !frame.reason.is_empty() => {
            HostError::Unreachable(format!("The host closed the stream: {}.", frame.reason))
        }
        _ => HostError::Unreachable("The host closed the stream.".to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::mpsc;
    use tungstenite::handshake::server::{Request, Response};
    use tungstenite::protocol::frame::coding::CloseCode;

    fn host(url: String) -> BotHost {
        serde_json::from_value(serde_json::json!({
            "url": url, "host_id": "h_1", "host_name": "ops", "device_id": "d_1",
            "token": "csb_a", "scopes": ["read"], "paired_at": "2026-12-12T00:00:00Z"
        }))
        .unwrap()
    }

    fn change(seq: i64, kind: &str) -> Message {
        Message::text(format!(
            r#"{{"seq":{seq},"at":"2026-12-12T03:12:41Z","type":"{kind}","data":{{}}}}"#
        ))
    }

    fn serve(
        script: impl FnOnce(&mut WebSocket<TcpStream>) + Send + 'static,
    ) -> (String, mpsc::Receiver<(String, Option<String>)>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let (tcp, _) = listener.accept().unwrap();
            #[allow(clippy::result_large_err)]
            let heard = |request: &Request, response: Response| {
                let token = request.headers().get("authorization");
                let token = token.and_then(|value| value.to_str().ok()).map(str::to_string);
                let _ = tx.send((request.uri().to_string(), token));
                Ok(response)
            };
            let mut socket = tungstenite::accept_hdr(tcp, heard).unwrap();
            script(&mut socket);
        });
        (url, rx)
    }

    fn close(socket: &mut WebSocket<TcpStream>, code: CloseCode, reason: &str) {
        let frame = CloseFrame { code, reason: reason.to_string().into() };
        socket.close(Some(frame)).unwrap();
        while socket.read().is_ok() {}
    }

    #[test]
    fn the_stream_reads_changes_past_pings_until_the_host_closes_it() {
        let (url, heard) = serve(|socket| {
            socket.send(change(7, "resync")).unwrap();
            socket.send(Message::Ping(vec![1].into())).unwrap();
            socket.send(change(8, "ask.opened")).unwrap();
            close(socket, CloseCode::Away, "the host is stopping");
        });
        let mut stream = open(&host(url), "0.9.5").unwrap();
        let heard = heard.recv().unwrap();
        assert_eq!(heard, ("/v1/stream".to_string(), Some("Bearer csb_a".to_string())));
        assert_eq!(stream.read().unwrap().kind, "resync");
        assert_eq!(stream.read().unwrap().seq, 8);
        let closed = stream.read().unwrap_err();
        let said = "The host closed the stream: the host is stopping.";
        assert_eq!(closed, HostError::Unreachable(said.to_string()));
    }

    #[test]
    fn a_stream_the_host_ends_for_a_signed_out_device_is_signed_out() {
        let (url, _) = serve(|socket| {
            close(socket, CloseCode::from(STREAM_SIGNED_OUT), "the host signed this device out");
        });
        let mut stream = open(&host(url), "0.9.5").unwrap();
        assert_eq!(stream.read().unwrap_err(), HostError::SignedOut);
    }

    #[test]
    fn a_refused_upgrade_reads_as_any_other_answer_of_the_host() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            let (mut tcp, _) = listener.accept().unwrap();
            let mut request = [0; 2048];
            let _ = tcp.read(&mut request);
            let body = r#"{"error":{"code":"revoked","message":"This device was signed out."}}"#;
            let reply = format!(
                "HTTP/1.1 401 Unauthorized\r\nContent-Type: application/json\r\n\
                 Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            tcp.write_all(reply.as_bytes()).unwrap();
        });
        assert_eq!(open(&host(url), "0.9.5").err(), Some(HostError::SignedOut));
    }

    #[test]
    fn a_host_that_stays_silent_ends_the_stream() {
        let (url, _) = serve(|_| std::thread::sleep(Duration::from_secs(2)));
        let mut stream = open_waiting(&host(url), "0.9.5", Duration::from_millis(200)).unwrap();
        assert!(matches!(stream.read(), Err(HostError::Unreachable(_))));
    }

    #[test]
    fn the_stream_is_on_the_hosts_own_path_with_its_scheme() {
        let url = |base: &str| stream_url(&host(base.to_string())).unwrap().to_string();
        assert_eq!(url("http://127.0.0.1:8231"), "ws://127.0.0.1:8231/v1/stream");
        assert_eq!(url("https://ops.example.com/bots"), "wss://ops.example.com/bots/v1/stream");
    }
}
