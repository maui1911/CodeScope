//! The plan's windows as the status bar reads them ([ADR-0032](../../docs/DECISIONS.md)): how full
//! the 5-hour session and the 7-day week are, and when each resets. The host reads them with its
//! own token, the one `claude setup-token` printed; whether that endpoint answers such a token is
//! README §10's open question 2, and without a reading the governor keeps to its no-reading rule.

use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::time::{Millis, parse_rfc3339};

/// Where the plan's windows are read.
pub const URL: &str = "https://api.anthropic.com/api/oauth/usage";

/// How long the endpoint may take.
const PATIENCE: Duration = Duration::from_secs(10);

/// The largest answer the host reads.
const ANSWER_MAX: usize = 64 * 1024;

/// One window: how full it is and when it resets.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Window {
    /// How much of it is used, `0` to `100`, and above when over.
    pub percent: f64,
    /// When it resets, if the answer said.
    pub resets_at: Option<Millis>,
}

/// A reading of the plan.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Reading {
    /// The 5-hour session.
    pub five_hour: Option<Window>,
    /// The 7-day week.
    pub seven_day: Option<Window>,
    /// When the host read it.
    pub at: Millis,
}

impl Reading {
    /// The window that is used up, the one that resets last when both are: what a plan limit
    /// waits for.
    pub fn used_up(&self) -> Option<Window> {
        [self.five_hour, self.seven_day]
            .into_iter()
            .flatten()
            .filter(|window| window.percent >= 100.0)
            .max_by_key(|window| window.resets_at.unwrap_or(Millis::MAX))
    }
}

/// The answer's windows, read at `at`; `None` for an answer that is no JSON object or has
/// neither window.
pub fn parse(body: &str, at: Millis) -> Option<Reading> {
    let root: Value = serde_json::from_str(body).ok()?;
    let root = root.as_object()?;
    let window = |key: &str| {
        let window = root.get(key)?;
        let percent = window.get("utilization")?.as_f64()?;
        let resets_at = window.get("resets_at").and_then(Value::as_str).and_then(parse_rfc3339);
        percent.is_finite().then_some(Window { percent, resets_at })
    };
    let (five_hour, seven_day) = (window("five_hour"), window("seven_day"));
    if five_hour.is_none() && seven_day.is_none() {
        return None;
    }
    Some(Reading { five_hour, seven_day, at })
}

/// Reads the plan at `url` with `token`, at `at`.
pub async fn fetch(url: &str, token: &str, at: Millis) -> Result<Reading> {
    let client = reqwest::Client::builder()
        .timeout(PATIENCE)
        .redirect(reqwest::redirect::Policy::none())
        .build()?;
    let mut response = client
        .get(url)
        .bearer_auth(token)
        .header("anthropic-beta", "oauth-2025-04-20")
        .header("user-agent", concat!("codescope-bots/", env!("CARGO_PKG_VERSION")))
        .send()
        .await
        .with_context(|| format!("reading {url}"))?;
    let status = response.status();
    if !status.is_success() {
        bail!("{url} answers {status}");
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.with_context(|| format!("reading {url}"))? {
        if bytes.len() + chunk.len() > ANSWER_MAX {
            bail!("{url} answers with more than 64 KiB");
        }
        bytes.extend_from_slice(&chunk);
    }
    let body = String::from_utf8_lossy(&bytes);
    parse(&body, at).with_context(|| format!("{url} answers with no plan reading"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    const BODY: &str = r#"{
        "five_hour":{"utilization":42.0,"resets_at":"2026-12-13T14:20:00.5+00:00"},
        "seven_day":{"utilization":63.5,"resets_at":null},"extra_usage":{"is_enabled":false}}"#;

    #[test]
    fn a_reading_has_each_window_and_when_it_resets() {
        let read = parse(BODY, 7).unwrap();
        let five = read.five_hour.unwrap();
        assert_eq!(five.percent, 42.0);
        assert_eq!(five.resets_at, parse_rfc3339("2026-12-13T14:20:00.500Z"));
        assert_eq!(read.seven_day, Some(Window { percent: 63.5, resets_at: None }));
        assert_eq!(read.at, 7);
        assert_eq!(read.used_up(), None);
        let partial = parse(r#"{"five_hour":{"resets_at":"x"},"seven_day":{"utilization":1}}"#, 0);
        let partial = partial.unwrap();
        assert_eq!(partial.five_hour, None, "no utilization, no window");
        assert_eq!(partial.seven_day.unwrap().resets_at, None);
        assert_eq!(parse("[]", 0), None);
        assert_eq!(parse("not json", 0), None);
    }

    #[test]
    fn a_used_up_window_is_the_one_that_resets_last() {
        let window = |percent, resets_at| Some(Window { percent, resets_at: Some(resets_at) });
        let both = Reading { five_hour: window(100.0, 10), seven_day: window(101.0, 99), at: 0 };
        assert_eq!(both.used_up().unwrap().resets_at, Some(99));
        let five = Reading { five_hour: window(100.0, 10), seven_day: window(80.0, 99), at: 0 };
        assert_eq!(five.used_up().unwrap().resets_at, Some(10));
    }

    /// Serves one request with `status` and `body` and hands back what it heard.
    async fn serve_once(status: &str, body: &str) -> (String, tokio::task::JoinHandle<String>) {
        let answer = format!(
            "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\
             connection: close\r\n\r\n{body}",
            body.len()
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/api/oauth/usage", listener.local_addr().unwrap());
        let heard = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = vec![0; 4096];
            let read = socket.read(&mut request).await.unwrap();
            socket.write_all(answer.as_bytes()).await.unwrap();
            String::from_utf8_lossy(&request[..read]).into_owned()
        });
        (url, heard)
    }

    #[tokio::test]
    async fn the_plan_is_read_with_the_hosts_token() {
        let body = r#"{"five_hour":{"utilization":12,"resets_at":null}}"#;
        let (url, heard) = serve_once("200 OK", body).await;
        let read = fetch(&url, "sk-ant-oat01-test", 5).await.unwrap();
        assert_eq!(read.five_hour.unwrap().percent, 12.0);
        let heard = heard.await.unwrap().to_lowercase();
        assert!(heard.starts_with("get /api/oauth/usage http/1.1"), "{heard}");
        assert!(heard.contains("authorization: bearer sk-ant-oat01-test"), "{heard}");
        assert!(heard.contains("anthropic-beta: oauth-2025-04-20"), "{heard}");

        let (url, _) = serve_once("401 Unauthorized", "").await;
        let error = fetch(&url, "t", 5).await.unwrap_err();
        assert!(format!("{error:#}").contains("401"), "{error:#}");
    }
}
