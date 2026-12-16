//! Types the bot host and CodeScope share. See `docs/bots/host-api.md`.

use serde::{Deserialize, Serialize};

pub mod api;

/// The host API's version: it rises with every change a client must know of, a new value of
/// one of the enums below included.
pub const API_VERSION: u32 = 1;

/// How soon a wake should run; the scheduler starts the highest first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Priority {
    /// Briefings, look-arounds and tidy-ups; held back first by the usage governor.
    Background,
    /// Support work.
    Normal,
    /// Alerts and the owner's own messages; never held back by the plan's ceilings.
    Urgent,
}

impl Priority {
    /// The name used in JSON and in the host's database.
    pub fn as_str(self) -> &'static str {
        match self {
            Priority::Background => "background",
            Priority::Normal => "normal",
            Priority::Urgent => "urgent",
        }
    }

    /// Reads the name `as_str` writes.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "background" => Some(Priority::Background),
            "normal" => Some(Priority::Normal),
            "urgent" => Some(Priority::Urgent),
            _ => None,
        }
    }
}

/// Characters that draw nothing, or turn the text after them around.
const INVISIBLE: [(char, char); 17] = [
    ('\u{00ad}', '\u{00ad}'),
    ('\u{034f}', '\u{034f}'),
    ('\u{061c}', '\u{061c}'),
    ('\u{115f}', '\u{1160}'),
    ('\u{17b4}', '\u{17b5}'),
    ('\u{180b}', '\u{180f}'),
    ('\u{200b}', '\u{200f}'),
    ('\u{2028}', '\u{202e}'),
    ('\u{2060}', '\u{206f}'),
    ('\u{2800}', '\u{2800}'),
    ('\u{3164}', '\u{3164}'),
    ('\u{feff}', '\u{feff}'),
    ('\u{ffa0}', '\u{ffa0}'),
    ('\u{fff9}', '\u{fffb}'),
    ('\u{1bca0}', '\u{1bca3}'),
    ('\u{1d173}', '\u{1d17a}'),
    ('\u{e0000}', '\u{e0fff}'),
];

/// Whether `c` is a control character other than a line break or a tab, draws nothing, or turns
/// the text after it around: a text that holds one can read as something it is not.
pub fn hides(c: char) -> bool {
    (c.is_control() && c != '\n' && c != '\t')
        || INVISIBLE
            .iter()
            .any(|(first, last)| (*first..=*last).contains(&c))
}

/// What kind of matter a case is; it decides what evidence closes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CaseKind {
    /// Something broke; closes on the readings after a fix.
    Incident,
    /// A customer's request; closes on the sent reply or the closed ticket.
    Support,
    /// A conversation the owner started; closes after a day of quiet.
    Chat,
    /// The host's own case: events no watch took, policy changes, sign-in trouble. Never closes.
    Host,
}

impl CaseKind {
    /// The name used in JSON and in the host's database.
    pub fn as_str(self) -> &'static str {
        match self {
            CaseKind::Incident => "incident",
            CaseKind::Support => "support",
            CaseKind::Chat => "chat",
            CaseKind::Host => "host",
        }
    }

    /// Reads the name `as_str` writes.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "incident" => Some(CaseKind::Incident),
            "support" => Some(CaseKind::Support),
            "chat" => Some(CaseKind::Chat),
            "host" => Some(CaseKind::Host),
            _ => None,
        }
    }
}

/// Where a case stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CaseStatus {
    /// Being worked on, or quiet with nothing asked.
    Open,
    /// At least one ask waits for the owner.
    NeedsYou,
    /// Closed by evidence or by the owner.
    Resolved,
}

impl CaseStatus {
    /// The name used in JSON and in the host's database.
    pub fn as_str(self) -> &'static str {
        match self {
            CaseStatus::Open => "open",
            CaseStatus::NeedsYou => "needs_you",
            CaseStatus::Resolved => "resolved",
        }
    }

    /// Reads the name `as_str` writes.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "open" => Some(CaseStatus::Open),
            "needs_you" => Some(CaseStatus::NeedsYou),
            "resolved" => Some(CaseStatus::Resolved),
            _ => None,
        }
    }
}

/// Where an ask stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AskStatus {
    /// Waiting for the owner.
    Open,
    /// The owner chose an option or wrote an answer.
    Answered,
    /// Nobody answered in time; its `on_expiry` option counts as the answer.
    Expired,
    /// Taken back by the bot, or by resolving its case.
    Withdrawn,
}

impl AskStatus {
    /// The name used in JSON and in the host's database.
    pub fn as_str(self) -> &'static str {
        match self {
            AskStatus::Open => "open",
            AskStatus::Answered => "answered",
            AskStatus::Expired => "expired",
            AskStatus::Withdrawn => "withdrawn",
        }
    }

    /// Reads the name `as_str` writes.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "open" => Some(AskStatus::Open),
            "answered" => Some(AskStatus::Answered),
            "expired" => Some(AskStatus::Expired),
            "withdrawn" => Some(AskStatus::Withdrawn),
            _ => None,
        }
    }
}

/// One lettered option of an ask.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AskOption {
    /// The letter the owner answers with, unique within the ask.
    pub key: String,
    /// A few words; the button's text.
    pub label: String,
    /// One line on what choosing it means.
    #[serde(default)]
    pub detail: String,
    /// Whether the asker advises this option.
    #[serde(default)]
    pub recommended: bool,
}

/// What a connector reports: something happened to a subject. See `docs/bots/connectors.md` §3.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Event {
    /// The connector's own ID for it; with `connector`, the key that drops a second delivery.
    pub id: String,
    /// The connector's name in `connectors.json`.
    pub connector: String,
    /// What happened, in the connector's words: `monitor.down`, `ticket.created`, `message`.
    pub kind: String,
    /// What it is about, starting with the connector's name: `kuma:monitor/12`.
    pub subject: String,
    /// Whoever caused it, in the connector's own kind of identity; absent for a machine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor: Option<serde_json::Value>,
    /// The bot an owner's message is for; ignored on anyone else's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<String>,
    /// When it happened, RFC 3339, as the service says.
    #[serde(default)]
    pub occurred_at: String,
    /// One line.
    #[serde(default)]
    pub title: String,
    /// The text, if any; outside text when someone outside wrote it.
    #[serde(default)]
    pub body: String,
    /// The connector's structured detail.
    #[serde(default)]
    pub data: serde_json::Value,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn priorities_order_urgent_highest() {
        assert!(Priority::Urgent > Priority::Normal);
        assert!(Priority::Normal > Priority::Background);
    }

    #[test]
    fn names_round_trip_through_parse() {
        for p in [Priority::Background, Priority::Normal, Priority::Urgent] {
            assert_eq!(Priority::parse(p.as_str()), Some(p));
            assert_eq!(serde_json::to_value(p).unwrap(), p.as_str());
        }
        for k in [
            CaseKind::Incident,
            CaseKind::Support,
            CaseKind::Chat,
            CaseKind::Host,
        ] {
            assert_eq!(CaseKind::parse(k.as_str()), Some(k));
            assert_eq!(serde_json::to_value(k).unwrap(), k.as_str());
        }
        for s in [CaseStatus::Open, CaseStatus::NeedsYou, CaseStatus::Resolved] {
            assert_eq!(CaseStatus::parse(s.as_str()), Some(s));
            assert_eq!(serde_json::to_value(s).unwrap(), s.as_str());
        }
        for s in [
            AskStatus::Open,
            AskStatus::Answered,
            AskStatus::Expired,
            AskStatus::Withdrawn,
        ] {
            assert_eq!(AskStatus::parse(s.as_str()), Some(s));
            assert_eq!(serde_json::to_value(s).unwrap(), s.as_str());
        }
    }

    #[test]
    fn an_option_needs_only_key_and_label() {
        let option: AskOption = serde_json::from_str(r#"{"key":"A","label":"Apply"}"#).unwrap();
        assert_eq!(option.detail, "");
        assert!(!option.recommended);
    }
}
