//! A bot that another bot asks its owner to make (`docs/bots/new-bot.md` §7): its name, what it is
//! for, and the words it begins with. It is the `~bot` proposal on an ask; this reads it and draws
//! it.

use std::sync::Arc;

use codescope_core::Theme;
use codescope_core::time::{secs_until, span};
use gpui::{AnyElement, IntoElement, ParentElement, SharedString, Styled, div, px};
use serde_json::Value;

use crate::bot_connect::{BYTES_MAX, HASH_MAX, empty, only, shows};
use crate::control_room::{chip, label, quiet_line};
use crate::proposal::{ProposalView, Standing};
use crate::theme;

/// The action of such a proposal.
pub(crate) const ACTION: &str = "~bot";

/// What CodeScope knows in it; one that holds more is not approved, as it would not show that.
const KEYS: [&str; 14] = [
    "id",
    "hash",
    "status",
    "option",
    "action",
    "effect",
    "valid_until",
    "by",
    "name",
    "purpose",
    "said",
    "commits",
    // On every proposal of an ask, absent or empty here.
    "input",
    "argv",
];

/// A `~bot` proposal, read for drawing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProposedView {
    pub name: String,
    pub purpose: String,
    /// What the bot hears first, as the words of its owner.
    pub said: String,
}

impl ProposedView {
    /// Reads `data`; `None` when it holds what CodeScope does not know or cannot show.
    pub fn read(data: &Value) -> Option<ProposedView> {
        let mut bytes = 0;
        if !only(data, &KEYS)
            || !shows(data, &mut bytes)
            || bytes > BYTES_MAX
            || data["effect"] != "change"
            || !empty(&data["argv"])
            || !empty(&data["input"])
            || data["hash"].as_str()?.len() > HASH_MAX
        {
            return None;
        }
        let words = |key: &str| {
            data[key].as_str().filter(|text| !text.trim().is_empty()).map(str::to_string)
        };
        words("by")?;
        Some(ProposedView {
            name: words("name")?,
            purpose: words("purpose")?,
            said: words("said")?,
        })
    }
}

fn standing(proposal: &ProposalView, now: f64) -> String {
    let until = proposal.valid_until.as_deref().and_then(|until| secs_until(until, now));
    let left = until.filter(|secs| *secs > 0.0).map(span);
    match (&proposal.standing, left) {
        (Standing::Open, None) => {
            "Its time is up: ask the bot to propose it again.".to_string()
        }
        (Standing::Open, Some(left)) => format!(
            "Choosing {} makes it. It then speaks to you in a chat of its own, under Bots. You \
             can for another {left}.",
            proposal.option
        ),
        (Standing::Settled(status), _) if status == "applying" => {
            "The host is making it now.".to_string()
        }
        (Standing::Settled(status), _) => format!("It is {status}."),
        _ => String::new(),
    }
}

/// The bot of `proposal`, drawn whole.
pub(crate) fn proposed_block(
    proposal: &ProposalView,
    view: &ProposedView,
    now: f64,
    theme: &Arc<Theme>,
) -> AnyElement {
    let (ink, dim) = (theme::ink(theme), theme::ink_dim(theme));
    let part =
        |title: &'static str| div().flex().flex_col().gap(px(4.0)).child(label(title, None));
    // What the bot wrote stands in a box, so that it can't write a line of the card's.
    let boxed = |text: &str| {
        div()
            .p(px(8.0))
            .rounded(px(4.0))
            .bg(theme::canvas(theme))
            .child(quiet_line(text.to_string(), ink))
    };
    div()
        .flex()
        .flex_col()
        .gap(px(12.0))
        .p(px(12.0))
        .rounded(px(6.0))
        .border_1()
        .border_color(theme::accent(theme))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .child(chip("NEW BOT", theme::accent(theme)))
                .child(
                    div()
                        .text_size(px(14.0))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(ink)
                        .child(SharedString::from(view.name.clone())),
                ),
        )
        .child(part("WHAT IT IS FOR").child(boxed(&view.purpose)))
        .child(part("WHAT IT HEARS THAT YOU SAID").child(boxed(&view.said)))
        .child(
            part("WHAT IT MAY REACH").child(quiet_line(
                "Nothing yet. It asks you what it still needs to know, and then proposes who it \
                 will be; you tick what it may reach.",
                ink,
            )),
        )
        .child(
            quiet_line(standing(proposal, now), dim)
                .pt(px(8.0))
                .border_t_1()
                .border_color(theme::divider(theme)),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn scout() -> Value {
        json!({
            "id": "p_1", "hash": "sha256:ab", "status": "open", "option": "A", "action": "~bot",
            "effect": "change", "by": "chief", "name": "Scout", "purpose": "Watches the backups.",
            "said": "Tell me when one is older than a day.\nEvery morning.",
            "commits": {}, "valid_until": "2027-01-01T00:00:00Z"
        })
    }

    #[test]
    fn a_proposed_bot_shows_all_that_it_begins_with() {
        let shown = ProposalView::read(&scout()).unwrap();
        assert!(shown.approvable() && !shown.editable() && !shown.command_shown());
        let view = shown.proposed.unwrap();
        assert_eq!((view.name.as_str(), view.purpose.as_str()), ("Scout", "Watches the backups."));
        assert_eq!(view.said, "Tell me when one is older than a day.\nEvery morning.");
    }

    #[test]
    fn what_codescope_cannot_show_is_not_approved() {
        for (key, value) in [
            ("extra", json!(1)),
            ("reach", json!({ "ssh": ["web-*"] })),
            ("argv", json!(["rm"])),
            ("input", json!({ "a": "b" })),
            ("name", json!(" ")),
            ("purpose", Value::Null),
            ("said", json!("Do\u{202e} this")),
            ("said", json!(["a"])),
            ("by", Value::Null),
            ("effect", json!("outward")),
        ] {
            let mut odd = scout();
            odd[key] = value;
            let shown = ProposalView::read(&odd).unwrap();
            assert!(shown.unreadable && !shown.approvable(), "{odd}");
        }
    }
}
