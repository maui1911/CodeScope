//! Who caused an event: the owner, a machine, a bot, or someone outside. The host decides it from the
//! connector's identity kind and `owner.json`; a connector never does. See `security.md` §3.

use serde_json::Value;

use crate::config::OwnerConfig;

/// Who an event came from, as the router sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    /// The owner: steers bots, and taints nothing.
    Owner,
    /// A service the owner runs, with no person behind the event; taints nothing.
    Machine,
    /// Another of the owner's bots, through the host: it asks or answers, and steers nothing. It
    /// taints what it writes on when its own case is tainted.
    Bot,
    /// Anyone else. Can open or join a case through a watch, and taints it.
    Outsider,
}

impl Origin {
    /// The name stored with an event.
    pub fn as_str(self) -> &'static str {
        match self {
            Origin::Owner => "owner",
            Origin::Machine => "machine",
            Origin::Bot => "bot",
            Origin::Outsider => "outsider",
        }
    }

    /// The origin stored as `text`.
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "owner" => Some(Origin::Owner),
            "machine" => Some(Origin::Machine),
            "bot" => Some(Origin::Bot),
            "outsider" => Some(Origin::Outsider),
            _ => None,
        }
    }
}

pub(crate) const IDENTITY_KINDS: [&str; 8] = [
    "codescope",
    "email",
    "freescout",
    "git",
    "matrix",
    "signal",
    "telegram",
    "whatsapp",
];

/// Resolves an event's actor. `identity` is the kind of identity the connector reports
/// (`telegram` for Telegram), `None` for a connector without people, such as Uptime Kuma.
pub fn resolve(owner: &OwnerConfig, identity: Option<&str>, actor: Option<&Value>) -> Origin {
    let Some(identity) = identity else {
        return if actor.is_none() {
            Origin::Machine
        } else {
            Origin::Outsider
        };
    };
    let Some(fields) = actor.and_then(Value::as_object) else {
        return Origin::Outsider;
    };
    if fields
        .keys()
        .any(|k| k != identity && IDENTITY_KINDS.contains(&k.as_str()))
    {
        return Origin::Outsider;
    }
    let Some(id) = fields.get(identity).and_then(Value::as_str) else {
        return Origin::Outsider;
    };
    let is_owner = match identity {
        "codescope" => true,
        "email" => {
            let authenticated = fields.get("dmarc").and_then(Value::as_str) == Some("pass")
                || fields.get("dkim_aligned").and_then(Value::as_bool) == Some(true);
            authenticated
                && owner
                    .ids
                    .get("email")
                    .is_some_and(|ids| ids.contains(id, true))
        }
        // A login on GitHub or Gitea is the same whatever its case.
        "git" => owner.ids.get("git").is_some_and(|ids| ids.contains(id, true)),
        kind => owner
            .ids
            .get(kind)
            .is_some_and(|ids| ids.contains(id, false)),
    };
    if is_owner {
        Origin::Owner
    } else {
        Origin::Outsider
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn owner() -> OwnerConfig {
        serde_json::from_value(json!({
            "ids": { "telegram": "123456789", "email": ["me@example.com"] }
        }))
        .unwrap()
    }

    #[test]
    fn a_service_without_people_is_a_machine() {
        assert_eq!(resolve(&owner(), None, None), Origin::Machine);
    }

    #[test]
    fn an_actor_on_a_connector_without_people_is_outside() {
        let actor = json!({ "telegram": "123456789" });
        assert_eq!(resolve(&owner(), None, Some(&actor)), Origin::Outsider);
    }

    #[test]
    fn the_owner_is_recognised_on_their_channel() {
        let actor = json!({ "telegram": "123456789" });
        assert_eq!(
            resolve(&owner(), Some("telegram"), Some(&actor)),
            Origin::Owner
        );
        let other = json!({ "telegram": "5" });
        assert_eq!(
            resolve(&owner(), Some("telegram"), Some(&other)),
            Origin::Outsider
        );
    }

    #[test]
    fn a_connector_cannot_report_another_channels_identity() {
        let actor = json!({ "telegram": "x", "email": "me@example.com", "dmarc": "pass" });
        assert_eq!(
            resolve(&owner(), Some("telegram"), Some(&actor)),
            Origin::Outsider
        );
        let only_other = json!({ "telegram": "123456789" });
        assert_eq!(
            resolve(&owner(), Some("email"), Some(&only_other)),
            Origin::Outsider
        );
    }

    #[test]
    fn mail_is_the_owners_only_when_authenticated() {
        let pass = json!({ "email": "Me@Example.com", "dmarc": "pass" });
        assert_eq!(resolve(&owner(), Some("email"), Some(&pass)), Origin::Owner);
        let dkim = json!({ "email": "me@example.com", "dkim_aligned": true });
        assert_eq!(resolve(&owner(), Some("email"), Some(&dkim)), Origin::Owner);
        let spf_only = json!({ "email": "me@example.com", "spf": "pass" });
        assert_eq!(
            resolve(&owner(), Some("email"), Some(&spf_only)),
            Origin::Outsider
        );
        let failed = json!({ "email": "me@example.com", "dmarc": "fail" });
        assert_eq!(
            resolve(&owner(), Some("email"), Some(&failed)),
            Origin::Outsider
        );
    }

    #[test]
    fn every_codescope_device_is_the_owner() {
        let actor = json!({ "codescope": "d_91c" });
        assert_eq!(
            resolve(&owner(), Some("codescope"), Some(&actor)),
            Origin::Owner
        );
    }

    #[test]
    fn a_person_channel_without_an_actor_is_outside() {
        assert_eq!(resolve(&owner(), Some("telegram"), None), Origin::Outsider);
        let number = json!({ "telegram": 123456789 });
        assert_eq!(
            resolve(&owner(), Some("telegram"), Some(&number)),
            Origin::Outsider
        );
    }
}
