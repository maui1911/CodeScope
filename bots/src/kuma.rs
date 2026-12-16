//! Uptime Kuma: what its webhook notification posts, and a reconcile from its `/metrics`. See
//! `docs/bots/connectors.md` §6.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use codescope_bots_proto::Event;
use rusqlite::{Connection, params};
use serde_json::{Map, Value, json};

use crate::api::AppState;
use crate::config::Repo;
use crate::connectors::{Connector, Kuma, Part, Picked};
use crate::hooks;
use crate::reads::clip;
use crate::router::{self, Routed};
use crate::time::{MINUTE, Millis, rfc3339};
use crate::webhook::{Draft, Once};

/// How often the host compares each Kuma's state with what it last heard.
pub const RECONCILE_EVERY: Duration = Duration::from_secs(5 * 60);

/// How long Kuma's `/metrics` may take to answer.
pub const PATIENCE: Duration = Duration::from_secs(30);

/// The most of Kuma's `/metrics` the host reads, in bytes.
pub const METRICS_MAX: usize = 4 * 1024 * 1024;

/// The most synthetic events one reconcile reports; the rest wait for the next round.
pub const REPORT_MAX: usize = 50;

/// How long the host trusts Kuma's hook over `/metrics`: Kuma sets its gauge only after it has
/// sent every notification of a beat.
pub const SETTLE: Millis = 2 * MINUTE;

const NAME_MAX: usize = 100;
const ID_DIGITS: usize = 18;
const TEXT_MAX: usize = 4_000;
const DOWN: &str = "monitor.down";
const UP: &str = "monitor.up";
const EXPIRING: &str = "monitor.cert_expiring";
/// Every event a Kuma reports.
pub const EVENTS: [&str; 3] = [DOWN, UP, EXPIRING];

/// The last `monitor.down` or `monitor.up` the host stored for one monitor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Last {
    /// `monitor.down` or `monitor.up`.
    pub kind: String,
    /// When it arrived, if Kuma's hook said it; none when a reconcile did.
    pub posted_at: Option<Millis>,
}

/// What Kuma's hook posted, read before anything is asked of Kuma.
#[derive(Debug, Clone, PartialEq)]
pub enum Posted {
    /// A beat that turned a monitor down or up.
    Beat(Draft),
    /// A certificate that expires soon; its monitor is found through `/metrics` by name.
    Cert(Cert),
    /// Any other message, such as the *Test* button's.
    Message(Draft),
}

/// What becomes of a hook's post.
#[derive(Debug, Clone, PartialEq)]
pub enum Heard {
    /// The event to store.
    Event(Box<Draft>),
    /// News of a monitor `connectors.json` does not pick: the event's kind, and why it is left.
    Ignored(String, String),
}

/// A certificate warning, as Kuma words it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cert {
    /// The monitor's name.
    pub monitor: String,
    /// The monitor's URL.
    pub url: String,
    /// Days until it expires.
    pub days: u32,
    /// Kuma's text, whole.
    pub text: String,
}

/// One monitor as `/metrics` reports it.
#[derive(Debug, Clone, PartialEq)]
pub struct Monitor {
    /// Kuma's ID.
    pub id: u64,
    /// `monitor_status`: 0 down, 1 up, 2 pending, 3 maintenance.
    pub status: f64,
    /// The other labels: `monitor_name`, `monitor_url`, `monitor_type` and so on.
    pub labels: BTreeMap<String, String>,
}

impl Monitor {
    /// What Kuma names it.
    pub fn name(&self) -> &str {
        self.labels.get("monitor_name").map(String::as_str).unwrap_or_default()
    }
}

/// What is wrong with the monitors `kuma` picks: those `/metrics` does not have among
/// `monitors`, as nothing would ever be heard of them.
pub fn unknown(kuma: &Kuma, monitors: &[Monitor]) -> Option<String> {
    let missing: Vec<String> = kuma
        .monitors
        .iter()
        .flatten()
        .filter(|picked: &&Picked| !monitors.iter().any(|m| picked.is(m.id, m.name())))
        .map(Picked::to_string)
        .collect();
    (!missing.is_empty()).then(|| {
        format!(
            "Kuma has no active monitor {}, which connectors.json picks: renamed, paused or gone",
            missing.join(", ")
        )
    })
}

/// Reads what Kuma's hook connector `name` posted.
pub fn read(name: &str, body: &[u8], now: Millis) -> Result<Posted, String> {
    let value: Value =
        serde_json::from_slice(body).map_err(|error| format!("the body is no JSON: {error}"))?;
    let text = value.get("msg").and_then(Value::as_str).unwrap_or_default();
    let (heartbeat, monitor) = (value.get("heartbeat"), value.get("monitor"));
    if let (Some(Value::Object(beat)), Some(Value::Object(monitor))) = (heartbeat, monitor) {
        let status = beat.get("status").and_then(Value::as_i64);
        if let Some(kind) = status.and_then(|status| match status {
            0 => Some(DOWN),
            1 => Some(UP),
            _ => None,
        }) {
            return beat_event(name, kind, beat, monitor, body, now).map(Posted::Beat);
        }
    }
    if let Some(cert) = cert(text) {
        return Ok(Posted::Cert(cert));
    }
    Ok(Posted::Message(message(name, text, body, now)))
}

/// The event a certificate warning makes: `monitor.cert_expiring` on the one monitor of its
/// name in `monitors`, else a `kuma.message`.
pub fn cert_event(
    name: &str,
    cert: &Cert,
    monitors: &[Monitor],
    body: &[u8],
    now: Millis,
) -> Draft {
    let mut ids: Vec<u64> = monitors
        .iter()
        .filter(|m| m.name() == cert.monitor)
        .map(|m| m.id)
        .collect();
    ids.dedup();
    let [id] = ids.as_slice() else {
        return message(name, &cert.text, body, now);
    };
    let shown = one_line(&cert.monitor, NAME_MAX);
    Draft {
        event: Event {
            id: String::new(),
            connector: name.to_string(),
            kind: EXPIRING.into(),
            subject: format!("{name}:monitor/{id}"),
            actor: None,
            to: None,
            occurred_at: rfc3339(now),
            title: format!("{shown}'s certificate expires in {} days", cert.days),
            body: clip(&cert.text, TEXT_MAX),
            data: json!({
                "monitor": { "id": id, "name": cert.monitor, "url": cert.url },
                "days": cert.days,
            }),
        },
        once: Once::body(body),
    }
}

/// Reads `[<monitor>][<url>] <type> certificate <name> will expire in <n> days`, also with
/// Kuma 1's *will be expired in*.
pub fn cert(text: &str) -> Option<Cert> {
    let rest = text.trim().strip_prefix('[')?;
    let (monitor, rest) = rest.split_once("][")?;
    let (url, rest) = rest.split_once("] ")?;
    let rest = rest.strip_suffix(" days")?;
    let (_, days) = rest
        .rsplit_once(" will expire in ")
        .or_else(|| rest.rsplit_once(" will be expired in "))?;
    Some(Cert {
        monitor: monitor.to_string(),
        url: url.to_string(),
        days: days.parse().ok()?,
        text: text.to_string(),
    })
}

fn beat_event(
    name: &str,
    kind: &str,
    beat: &Map<String, Value>,
    monitor: &Map<String, Value>,
    body: &[u8],
    now: Millis,
) -> Result<Draft, String> {
    let id = monitor
        .get("id")
        .or_else(|| beat.get("monitorID"))
        .and_then(Value::as_i64)
        .ok_or("the monitor has no numeric id")?;
    let monitor_name = monitor.get("name").and_then(Value::as_str).unwrap_or_default();
    let shown = one_line(monitor_name, NAME_MAX);
    let shown = if shown.is_empty() { format!("monitor {id}") } else { shown };
    let time = beat.get("time").and_then(Value::as_str).filter(|t| is_plain(t));
    let status = if kind == DOWN { 0 } else { 1 };
    let (event_id, once) = match time {
        Some(time) => (format!("monitor/{id}/{status}/{time}"), Once::Sent),
        None => (String::new(), Once::body(body)),
    };
    let said = beat.get("msg").and_then(Value::as_str).unwrap_or_default();
    let target = target(monitor);
    let text = match (said.trim(), target.is_empty()) {
        ("", _) => target,
        (said, true) => said.to_string(),
        (said, false) => format!("{said}\n\n{target}"),
    };
    let word = if kind == DOWN { "down" } else { "up" };
    Ok(Draft {
        event: Event {
            id: event_id,
            connector: name.to_string(),
            kind: kind.to_string(),
            subject: format!("{name}:monitor/{id}"),
            actor: None,
            to: None,
            occurred_at: time.and_then(occurred).unwrap_or_else(|| rfc3339(now)),
            title: format!("{shown} is {word}"),
            body: clip(&text, TEXT_MAX),
            data: json!({
                "monitor": pick(monitor, &["id", "name", "url", "hostname", "port", "type",
                                           "interval"]),
                "heartbeat": pick(beat, &["status", "time", "msg", "ping", "duration",
                                          "retries", "lastDownTime", "localDateTime",
                                          "timezone"]),
            }),
        },
        once,
    })
}

fn message(name: &str, text: &str, body: &[u8], now: Millis) -> Draft {
    let title = one_line(text, 200);
    Draft {
        event: Event {
            id: String::new(),
            connector: name.to_string(),
            kind: "kuma.message".into(),
            subject: format!("{name}:message"),
            actor: None,
            to: None,
            occurred_at: rfc3339(now),
            title: if title.is_empty() { "A message from Uptime Kuma".into() } else { title },
            body: clip(text, TEXT_MAX),
            data: json!({ "msg": text }),
        },
        once: Once::body(body),
    }
}

fn target(monitor: &Map<String, Value>) -> String {
    let text = |key: &str| match monitor.get(key) {
        Some(Value::String(text)) if !text.is_empty() && text != "https://" => {
            Some(text.clone())
        }
        Some(Value::Number(number)) => Some(number.to_string()),
        _ => None,
    };
    let at = text("url").or_else(|| {
        let host = text("hostname")?;
        Some(match text("port") {
            Some(port) => format!("{host}:{port}"),
            None => host,
        })
    });
    match (text("type"), at) {
        (Some(kind), Some(at)) => format!("{kind} check of {at}"),
        (None, Some(at)) => at,
        (Some(kind), None) => format!("{kind} check"),
        (None, None) => String::new(),
    }
}

fn pick(fields: &Map<String, Value>, keys: &[&str]) -> Value {
    Value::Object(
        keys.iter()
            .filter_map(|key| Some((key.to_string(), fields.get(*key)?.clone())))
            .collect(),
    )
}

fn is_plain(text: &str) -> bool {
    !text.is_empty() && text.len() <= 64 && !text.chars().any(char::is_control)
}

/// Kuma's beat time, `2026-12-11 10:00:00.123` in UTC, as RFC 3339; `None` for another shape.
pub fn occurred(time: &str) -> Option<String> {
    let time = time.trim().trim_end_matches('Z');
    let bytes = time.as_bytes();
    let digits = |range: std::ops::Range<usize>| {
        bytes.get(range).is_some_and(|b| b.iter().all(u8::is_ascii_digit))
    };
    let fits = bytes.len() >= 19
        && digits(0..4)
        && bytes[4] == b'-'
        && digits(5..7)
        && bytes[7] == b'-'
        && digits(8..10)
        && matches!(bytes[10], b' ' | b'T')
        && digits(11..13)
        && bytes[13] == b':'
        && digits(14..16)
        && bytes[16] == b':'
        && digits(17..19)
        && match &bytes[19..] {
            [] => true,
            [b'.', fraction @ ..] => {
                !fraction.is_empty() && fraction.iter().all(u8::is_ascii_digit)
            }
            _ => false,
        };
    fits.then(|| format!("{}T{}Z", &time[..10], &time[11..]))
}

fn one_line(text: &str, max: usize) -> String {
    let words: Vec<&str> = text
        .split(|c: char| c.is_control() || c.is_whitespace())
        .filter(|word| !word.is_empty())
        .collect();
    clip(&words.join(" "), max)
}

/// Reads Kuma's `/metrics` at `kuma.url` with `key`: each monitor's status and labels.
pub async fn monitors(kuma: &Kuma, key: &str) -> Result<Vec<Monitor>> {
    let url = format!("{}/metrics", kuma.url.trim_end_matches('/'));
    let client = reqwest::Client::builder()
        .timeout(PATIENCE)
        .redirect(reqwest::redirect::Policy::none())
        .build()?;
    let mut response = client
        .get(&url)
        .basic_auth("", Some(key))
        .send()
        .await
        .with_context(|| format!("reading {url}"))?;
    match response.status().as_u16() {
        200 => {}
        404 => bail!("{url} answers 404: Kuma's Prometheus endpoint is off, or the url is wrong"),
        401 | 403 => bail!("{url} refuses the metrics key ({})", response.status()),
        _ => bail!("{url} answers {}", response.status()),
    }
    let too_large = || anyhow::anyhow!("{url} answers with more than 4 MiB");
    if response.content_length().is_some_and(|length| length > METRICS_MAX as u64) {
        return Err(too_large());
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.with_context(|| format!("reading {url}"))? {
        if bytes.len() + chunk.len() > METRICS_MAX {
            return Err(too_large());
        }
        bytes.extend_from_slice(&chunk);
    }
    let text = String::from_utf8_lossy(&bytes);
    let monitors = parse(&text);
    if monitors.is_empty() && text.lines().any(|line| line.starts_with("monitor_status{")) {
        bail!("{url} names no monitor_id; the host reads Uptime Kuma 2 or later");
    }
    Ok(monitors)
}

/// The monitors in Prometheus text: each `monitor_status` series with a `monitor_id`.
pub fn parse(text: &str) -> Vec<Monitor> {
    text.lines()
        .filter_map(series)
        .filter(|(name, _, _)| name == "monitor_status")
        .filter_map(|(_, mut labels, value)| {
            let id = labels.remove("monitor_id")?;
            let digits = !id.is_empty() && id.len() <= ID_DIGITS;
            (digits && id.bytes().all(|b| b.is_ascii_digit())).then_some(Monitor {
                id: id.parse().ok()?,
                status: value,
                labels,
            })
        })
        .collect()
}

fn series(line: &str) -> Option<(String, BTreeMap<String, String>, f64)> {
    let line = line.trim();
    if line.is_empty() || line.starts_with('#') {
        return None;
    }
    let end = line.find(|c: char| c == '{' || c.is_whitespace())?;
    let (name, mut rest) = line.split_at(end);
    let mut labels = BTreeMap::new();
    if let Some(inner) = rest.strip_prefix('{') {
        let mut chars = inner.char_indices();
        loop {
            let (start, c) = chars.next()?;
            match c {
                '}' => {
                    rest = &inner[start + 1..];
                    break;
                }
                ',' | ' ' => continue,
                _ => {}
            }
            let eq = inner[start..].find('=')? + start;
            let label = inner[start..eq].trim().to_string();
            while chars.next()?.0 < eq {}
            if chars.next()?.1 != '"' {
                return None;
            }
            let mut value = String::new();
            loop {
                match chars.next()?.1 {
                    '"' => break,
                    '\\' => match chars.next()?.1 {
                        'n' => value.push('\n'),
                        other => value.push(other),
                    },
                    other => value.push(other),
                }
            }
            labels.insert(label, value);
        }
    }
    let value = rest.split_whitespace().next()?.parse().ok()?;
    Some((name.to_string(), labels, value))
}

/// What the host last heard of each monitor of connector `name`: the subject's last
/// `monitor.down` or `monitor.up`, and an event ID no later than any of them, so an event
/// stored while it looked counts as heard after.
pub fn heard(conn: &Connection, name: &str) -> Result<(BTreeMap<String, Last>, i64)> {
    let newest: i64 = conn.query_row("SELECT COALESCE(MAX(id), 0) FROM events", [], |r| r.get(0))?;
    let mut query = conn.prepare(
        "SELECT subject, kind, received_at, external_id GLOB ?4 FROM events
         WHERE connector = ?1 AND kind IN (?2, ?3) ORDER BY id",
    )?;
    let rows = query.query_map(params![name, DOWN, UP, "*/reconcile/*"], |row| {
        let posted_at = (!row.get::<_, bool>(3)?).then(|| row.get(2)).transpose()?;
        Ok((row.get::<_, String>(0)?, Last { kind: row.get(1)?, posted_at }))
    })?;
    let mut last = BTreeMap::new();
    for row in rows {
        let (subject, heard) = row?;
        last.insert(subject, heard);
    }
    Ok((last, newest))
}

/// The monitors whose state in `monitors` differs from `heard`: down when the host last heard
/// otherwise or nothing, up when it last heard down. Pending and maintenance never differ, nor
/// does a monitor Kuma's hook told of at or after `settled`.
pub fn differing<'a>(
    name: &str,
    monitors: &'a [Monitor],
    heard: &BTreeMap<String, Last>,
    settled: Millis,
) -> Vec<(&'a Monitor, &'static str)> {
    monitors
        .iter()
        .filter_map(|monitor| {
            let last = heard.get(&format!("{name}:monitor/{}", monitor.id));
            if last.and_then(|last| last.posted_at).is_some_and(|at| at >= settled) {
                return None;
            }
            let last = last.map(|last| last.kind.as_str());
            let kind = if monitor.status == 0.0 && last != Some(DOWN) {
                DOWN
            } else if monitor.status == 1.0 && last == Some(DOWN) {
                UP
            } else {
                return None;
            };
            Some((monitor, kind))
        })
        .collect()
}

/// Stores a synthetic event for each of `differing`, unless the hook reported on its monitor
/// after event `newest`; returns the subjects reported.
pub fn report(
    conn: &Connection,
    repo: &Repo,
    name: &str,
    differing: &[(&Monitor, &'static str)],
    newest: i64,
    now: Millis,
) -> Result<Vec<String>> {
    let mut reported = Vec::new();
    for (monitor, kind) in differing {
        let subject = format!("{name}:monitor/{}", monitor.id);
        let since: bool = conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM events WHERE connector = ?1 AND subject = ?2
                 AND id > ?3)",
            params![name, subject, newest],
            |row| row.get(0),
        )?;
        if since {
            continue;
        }
        let label = |key: &str| match monitor.labels.get(key).map(String::as_str) {
            None | Some("" | "null") => Value::Null,
            Some(text) => json!(text),
        };
        let port = monitor.labels.get("monitor_port").and_then(|port| port.parse::<u16>().ok());
        let shown = one_line(monitor.name(), NAME_MAX);
        let shown = if shown.is_empty() { format!("monitor {}", monitor.id) } else { shown };
        let word = if *kind == DOWN { "down" } else { "up" };
        let status = if *kind == DOWN { 0 } else { 1 };
        let event = Event {
            id: format!("monitor/{}/{status}/reconcile/{now}", monitor.id),
            connector: name.to_string(),
            kind: kind.to_string(),
            subject: subject.clone(),
            actor: None,
            to: None,
            occurred_at: rfc3339(now),
            title: format!("{shown} is {word}"),
            body: format!(
                "Uptime Kuma's /metrics says the monitor is {word}; the host heard no hook that \
                 said so."
            ),
            data: json!({
                "monitor": {
                    "id": monitor.id, "name": label("monitor_name"), "url": label("monitor_url"),
                    "hostname": label("monitor_hostname"), "port": port,
                    "type": label("monitor_type"),
                },
                "synthetic": true,
            }),
        };
        if !matches!(router::route(conn, repo, &event, None, now)?, Routed::Duplicate) {
            reported.push(subject);
        }
    }
    Ok(reported)
}

/// Compares Kuma `name`'s `/metrics` with what the host last heard, and reports the difference
/// as synthetic events; a failure is the connector's health, logged when it changes.
pub async fn reconcile(state: &AppState, secrets: &Path, name: &str, kuma: &Kuma) {
    let outcome = reconcile_once(state, secrets, name, kuma).await;
    hooks::reconciled(state, name, outcome).await;
}

async fn reconcile_once(
    state: &AppState,
    secrets: &Path,
    name: &str,
    kuma: &Kuma,
) -> Result<(Vec<String>, usize)> {
    let key = hooks::secret(secrets, &kuma.metrics_key.secret).map_err(anyhow::Error::msg)?;
    let owned = name.to_string();
    let (heard, newest) = state.db.read(move |conn| heard(conn, &owned)).await?;
    let settled = state.now() - SETTLE;
    let mut monitors = monitors(kuma, &key).await?;
    // The repo may have moved on during the read, and pick other monitors since, or another Kuma.
    let repo = state.repo();
    let kuma = match repo.connectors.get(name) {
        Some(Connector::Kuma(now)) if now.url == kuma.url => now,
        _ => return Ok((Vec::new(), 0)),
    };
    hooks::health(state, name, Part::Monitors, unknown(kuma, &monitors)).await;
    monitors.retain(|monitor| kuma.follows(monitor.id, monitor.name()));
    let owned = name.to_string();
    let now = state.now();
    state
        .db
        .write(move |tx| {
            let differing = differing(&owned, &monitors, &heard, settled);
            let shown = differing.len().min(REPORT_MAX);
            let reported = report(tx, &repo, &owned, &differing[..shown], newest, now)?;
            Ok((reported, differing.len() - shown))
        })
        .await
}

/// What Kuma's hook connector `name` posted, asking `/metrics` for a certificate warning's
/// monitor; why it cannot be read is said to the sender.
pub async fn draft(
    state: &AppState,
    secrets: &Path,
    name: &str,
    kuma: &Kuma,
    body: &[u8],
) -> Result<Heard, String> {
    let now = state.now();
    let cert = match read(name, body, now)? {
        Posted::Beat(draft) | Posted::Message(draft) => return Ok(followed(kuma, draft)),
        Posted::Cert(cert) => cert,
    };
    let looked = match hooks::secret(secrets, &kuma.metrics_key.secret) {
        Ok(key) => monitors(kuma, &key).await,
        Err(why) => Err(anyhow::Error::msg(why)),
    };
    let found = match looked {
        Ok(found) => found,
        Err(error) => {
            let why = format!("{error:#}");
            if state.connectors.fail(name, Part::Reconcile, &why) {
                eprintln!("codescope-bots: connector {name}: {why}");
                let data =
                    json!({ "connector": name, "part": Part::Reconcile.as_str(), "why": why });
                hooks::note(state, "connector.failing", data).await;
            }
            Vec::new()
        }
    };
    Ok(followed(kuma, cert_event(name, &cert, &found, body, now)))
}

/// `draft`, unless it is about a monitor `kuma` does not pick. A message about none is kept.
fn followed(kuma: &Kuma, draft: Draft) -> Heard {
    let event = &draft.event;
    let id = event.subject.rsplit_once(":monitor/").and_then(|(_, id)| id.parse().ok());
    let name = event.data.pointer("/monitor/name").and_then(Value::as_str).unwrap_or_default();
    match id {
        Some(id) if !kuma.follows(id, name) => Heard::Ignored(
            event.kind.clone(),
            format!("connectors.json does not pick monitor {id} among this Kuma's monitors"),
        ),
        _ => Heard::Event(Box::new(draft)),
    }
}

#[cfg(test)]
mod tests;
