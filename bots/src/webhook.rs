//! A generic webhook: a JSON body made an event by the map in `connectors.json`. See
//! `docs/bots/connectors.md` §5.

use codescope_bots_proto::Event;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::connectors::{self, Webhook};
use crate::reads::clip;
use crate::time::{Millis, rfc3339};

/// The longest subject, title and sender's ID a hook's body may give, in characters.
pub const FIELD_MAX: usize = 200;

/// The longest the event's text grows from the body, in characters.
pub const TEXT_MAX: usize = 20_000;

/// An event a hook made, and how a second delivery of it is known.
#[derive(Debug, Clone, PartialEq)]
pub struct Draft {
    /// The event; its `id` is filled in when it is stored for [`Once::Body`].
    pub event: Event,
    /// What makes a second delivery the same.
    pub once: Once,
}

/// How a second delivery of an event is known.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Once {
    /// By the event's ID, the sender's own with the kind: the events table keeps one.
    Sent,
    /// By the body's SHA-256 as hex, for a day.
    Body(String),
}

impl Once {
    /// The SHA-256 of `body`, as hex.
    pub fn body(body: &[u8]) -> Self {
        Once::Body(
            Sha256::digest(body)
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect(),
        )
    }
}

/// The event the hook `name` makes of `body`, or why it makes none, said to the sender.
pub fn event(name: &str, hook: &Webhook, body: &[u8], now: Millis) -> Result<Draft, String> {
    let value: Value =
        serde_json::from_slice(body).map_err(|error| format!("the body is no JSON: {error}"))?;
    let map = &hook.map;
    let kind = take(&value, &map.kind)?;
    if !connectors::is_kind(&kind) {
        return Err(format!(
            "the kind {:?} takes letters, digits, '.', '_' and '-', at most 64",
            clip(&kind, FIELD_MAX)
        ));
    }
    let subject = field(&value, &map.subject, "subject")?;
    let title = match &map.title {
        Some(spec) => clip(&one_line(&take(&value, spec)?), FIELD_MAX),
        None => kind.clone(),
    };
    let (id, once) = match &map.id {
        Some(spec) => (format!("id/{kind}/{}", field(&value, spec, "id")?), Once::Sent),
        None => (String::new(), Once::body(body)),
    };
    let text = serde_json::to_string_pretty(&value).unwrap_or_default();
    Ok(Draft {
        event: Event {
            id,
            connector: name.to_string(),
            kind,
            subject: format!("{name}:{subject}"),
            actor: hook.outside.then(|| json!({ "webhook": name })),
            to: None,
            occurred_at: rfc3339(now),
            title,
            body: clip(&text, TEXT_MAX),
            data: value,
        },
        once,
    })
}

fn take(body: &Value, spec: &str) -> Result<String, String> {
    if !connectors::is_pointer(spec) {
        return Ok(spec.to_string());
    }
    match body.pointer(spec) {
        Some(Value::String(text)) => Ok(text.clone()),
        Some(Value::Number(number)) => Ok(number.to_string()),
        Some(Value::Bool(flag)) => Ok(flag.to_string()),
        Some(Value::Array(_) | Value::Object(_)) => Err(format!("{spec} holds no text")),
        Some(Value::Null) | None => Err(format!("the body has nothing at {spec}")),
    }
}

fn field(body: &Value, spec: &str, name: &str) -> Result<String, String> {
    let text = take(body, spec)?;
    if text.trim().is_empty() || text.chars().any(char::is_control) {
        return Err(format!("the {name} at {spec} is empty or holds a control character"));
    }
    if text.chars().count() > FIELD_MAX {
        return Err(format!("the {name} at {spec} is longer than {FIELD_MAX} characters"));
    }
    Ok(text)
}

fn one_line(text: &str) -> String {
    text.split(|c: char| c.is_control() || c.is_whitespace())
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connectors::Mapping;

    fn hook(kind: &str, subject: &str, title: Option<&str>, id: Option<&str>) -> Webhook {
        Webhook {
            token: None,
            signature: None,
            map: Mapping {
                kind: kind.into(),
                subject: subject.into(),
                title: title.map(Into::into),
                id: id.map(Into::into),
            },
            outside: false,
        }
    }

    #[test]
    fn a_body_is_mapped_by_pointers_and_fixed_text() {
        let body = br#"{ "run": 812, "job": { "name": "nightly" }, "ok": false,
                         "message": "backup failed:\n disk full" }"#;
        let hook = hook("backup.failed", "/job/name", Some("/message"), Some("/run"));
        let draft = event("backups", &hook, body, 1_800_000_000_000).unwrap();
        assert_eq!(draft.once, Once::Sent);
        let event = draft.event;
        assert_eq!(event.id, "id/backup.failed/812");
        assert_eq!(event.connector, "backups");
        assert_eq!(event.kind, "backup.failed");
        assert_eq!(event.subject, "backups:nightly");
        assert_eq!(event.title, "backup failed: disk full");
        assert_eq!(event.actor, None);
        assert_eq!(event.data["job"]["name"], "nightly");
        assert!(event.body.contains("\"run\": 812"), "{}", event.body);
        assert_eq!(event.occurred_at, rfc3339(1_800_000_000_000));
    }

    #[test]
    fn one_run_of_the_sender_makes_one_event_of_each_kind() {
        let hook = hook("/event", "/app", None, Some("/run"));
        let started = br#"{ "event": "deploy.started", "app": "web", "run": 41 }"#;
        let failed = br#"{ "event": "deploy.failed", "app": "web", "run": 41 }"#;
        let started = event("deploys", &hook, started, 0).unwrap().event.id;
        let failed = event("deploys", &hook, failed, 0).unwrap().event.id;
        assert_eq!(started, "id/deploy.started/41");
        assert_eq!(failed, "id/deploy.failed/41");
    }

    #[test]
    fn without_an_id_the_body_is_the_key_and_without_a_title_the_kind_is() {
        let hook = hook("/event", "deploy", None, None);
        let draft = event("deploys", &hook, br#"{ "event": "deploy.done" }"#, 0).unwrap();
        assert_eq!(draft.event.title, "deploy.done");
        assert_eq!(draft.event.subject, "deploys:deploy");
        let again = event("deploys", &hook, br#"{ "event": "deploy.done" }"#, 9).unwrap();
        assert_eq!(draft.once, again.once);
        let other = event("deploys", &hook, br#"{"event": "deploy.done"}"#, 0).unwrap();
        assert_ne!(draft.once, other.once, "the bytes are the key, not the value");
        let Once::Body(hash) = draft.once else { panic!() };
        assert_eq!(hash.len(), 64);
    }

    #[test]
    fn an_outside_hook_names_itself_as_the_actor() {
        let mut hook = hook("form.sent", "form", None, None);
        hook.outside = true;
        let draft = event("contact", &hook, b"{}", 0).unwrap();
        assert_eq!(draft.event.actor, Some(json!({ "webhook": "contact" })));
    }

    #[test]
    fn a_body_that_does_not_fit_the_map_says_why() {
        let cases: [(&[u8], Webhook, &str); 7] = [
            (b"not json", hook("k", "s", None, None), "the body is no JSON"),
            (b"{}", hook("/event", "s", None, None), "nothing at /event"),
            (br#"{"e": "a b"}"#, hook("/e", "s", None, None), "the kind \"a b\""),
            (br#"{"s": {"a": 1}}"#, hook("k", "/s", None, None), "/s holds no text"),
            (br#"{"s": "a\nb"}"#, hook("k", "/s", None, None), "control character"),
            (br#"{"s": " "}"#, hook("k", "/s", None, None), "subject at /s is empty"),
            (br#"{"i": null}"#, hook("k", "s", None, Some("/i")), "nothing at /i"),
        ];
        for (body, hook, says) in cases {
            let why = event("h", &hook, body, 0).unwrap_err();
            assert!(why.contains(says), "{says}: {why}");
        }
        let long = format!(r#"{{"s": "{}"}}"#, "x".repeat(FIELD_MAX + 1));
        let why = event("h", &hook("k", "/s", None, None), long.as_bytes(), 0).unwrap_err();
        assert!(why.contains("longer than 200"), "{why}");
    }

    #[test]
    fn a_long_body_is_clipped_in_the_text_and_whole_in_the_data() {
        let long = format!(r#"{{"log": "{}"}}"#, "x".repeat(TEXT_MAX * 2));
        let draft = event("h", &hook("k", "s", None, None), long.as_bytes(), 0).unwrap();
        assert_eq!(draft.event.body.chars().count(), TEXT_MAX + 1);
        assert_eq!(draft.event.data["log"].as_str().unwrap().len(), TEXT_MAX * 2);
    }
}
