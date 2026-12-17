//! The form that connects a mailbox (`docs/bots/new-bot.md` §8.4): its address, the servers the
//! host signs in at, and what the bot may send. It is the `~mailbox` proposal on an ask; this reads
//! it and draws it. The password is typed in the dialog that its option opens.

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
pub(crate) const ACTION: &str = "~mailbox";

/// What CodeScope knows in it; one that holds more is not approved, as it would not show that.
const KEYS: [&str; 20] = [
    "id",
    "hash",
    "status",
    "option",
    "action",
    "effect",
    "valid_until",
    "bot",
    "bot_name",
    "name",
    "title",
    "user",
    "reads_at",
    "sends_at",
    "sends",
    "found",
    "help",
    "commits",
    // On every proposal of an ask, absent or empty here.
    "input",
    "argv",
];

/// A `~mailbox` proposal, read for drawing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MailboxView {
    pub address: String,
    pub bot: String,
    /// The name the host signs in with.
    pub user: String,
    /// `imap.example.com:993 with TLS`.
    pub reads_at: String,
    /// Where answers go out; none for a mailbox the host only reads.
    pub sends_at: Option<String>,
    /// Whether the bot may draft answers, and send each one its owner approves.
    pub sends: bool,
    /// How the host knows the servers.
    pub found: String,
    /// Where the password comes from, when it is not the one of the account.
    pub help: String,
}

impl MailboxView {
    /// Reads `data`; `None` when it holds what CodeScope does not know or cannot show.
    pub fn read(data: &Value) -> Option<MailboxView> {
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
        let words = |key: &str| data[key].as_str().filter(|text| !text.is_empty());
        let sends_at = match &data["sends_at"] {
            Value::Null => None,
            at => Some(at.as_str()?.to_string()),
        };
        let sends = data["sends"].as_bool()?;
        if sends && sends_at.is_none() {
            return None;
        }
        Some(MailboxView {
            address: words("title")?.to_string(),
            bot: words("bot_name")?.to_string(),
            user: words("user")?.to_string(),
            reads_at: words("reads_at")?.to_string(),
            sends_at,
            sends,
            found: data["found"].as_str()?.to_string(),
            help: data["help"].as_str()?.to_string(),
        })
    }
}

/// What choosing its option does now, or why that does nothing.
fn standing(proposal: &ProposalView, now: f64) -> String {
    let until = proposal.valid_until.as_deref().and_then(|until| secs_until(until, now));
    let left = until.filter(|secs| *secs > 0.0).map(span);
    match (&proposal.standing, left) {
        (Standing::Open, None) => "Its time is up: ask the bot to connect it again.".to_string(),
        (Standing::Open, Some(left)) => format!(
            "Choosing {} asks for the password. The host signs in with it, and keeps it only when \
             that works. You can for another {left}.",
            proposal.option
        ),
        (Standing::Settled(status), _) if status == "applying" => {
            "The host is signing in now.".to_string()
        }
        (Standing::Settled(status), _) => format!("It is {status}."),
        _ => String::new(),
    }
}

/// The form of `proposal`, drawn whole.
pub(crate) fn mailbox_block(
    proposal: &ProposalView,
    view: &MailboxView,
    now: f64,
    theme: &Arc<Theme>,
) -> AnyElement {
    let (ink, dim) = (theme::ink(theme), theme::ink_dim(theme));
    let part =
        |title: &'static str| div().flex().flex_col().gap(px(4.0)).child(label(title, None));
    let boxed = || {
        div().flex().flex_col().gap(px(2.0)).p(px(8.0)).rounded(px(4.0)).bg(theme::canvas(theme))
    };
    let mono = |text: String| {
        let text = SharedString::from(text);
        div().text_size(px(11.5)).font(theme::font_mono()).text_color(dim).child(text)
    };
    let servers = boxed()
        .child(mono(format!("in   {}", view.reads_at)))
        .children(view.sends_at.as_ref().map(|at| mono(format!("out  {at}"))))
        .child(mono(format!("as   {}", view.user)));
    let does = if view.sends {
        format!(
            "{} drafts answers to the mail it gets, and sends one only after you approved it.",
            view.bot
        )
    } else {
        format!("{} can't send mail from it.", view.bot)
    };
    let gets = format!("It gets none of the mail yet: {} asks you for that next.", view.bot);
    let help = (!view.help.is_empty()).then(|| quiet_line(view.help.clone(), ink));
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
                .child(chip("MAILBOX", theme::accent(theme)))
                .child(
                    div()
                        .text_size(px(14.0))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(ink)
                        .child(SharedString::from(view.address.clone())),
                ),
        )
        .child(
            part("SERVERS").child(servers).child(quiet_line(view.found.clone(), dim)),
        )
        .child(
            part("WHAT THE BOT MAY DO")
                .child(quiet_line(does, ink))
                .child(quiet_line(gets, dim)),
        )
        .child(
            part("PASSWORD")
                .child(quiet_line(
                    "Only the host gets it, for these servers; the bot never sees it.",
                    ink,
                ))
                .children(help),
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

    fn form() -> Value {
        json!({
            "id": "p_1", "hash": "sha256:ab", "status": "open", "option": "A",
            "action": "~mailbox", "effect": "change", "bot": "penny", "bot_name": "Penny",
            "name": "ann", "title": "ann@books.example", "user": "ann@books.example",
            "reads_at": "imap.books.example:993 with TLS",
            "sends_at": "smtp.books.example:587 with STARTTLS", "sends": true,
            "found": "books.example itself names these servers.", "help": "",
            "commits": { "bots": "1a2b" }, "valid_until": "2027-01-01T00:00:00Z"
        })
    }

    #[test]
    fn a_mailboxs_form_says_where_the_password_goes_and_what_the_bot_may_send() {
        let shown = ProposalView::read(&form()).unwrap();
        assert!(shown.approvable() && !shown.editable() && !shown.command_shown());
        let view = shown.mailbox.unwrap();
        assert_eq!(view.reads_at, "imap.books.example:993 with TLS");
        assert!(view.sends && view.sends_at.is_some());
        let mut only_reads = form();
        only_reads["sends"] = json!(false);
        only_reads["sends_at"] = Value::Null;
        assert!(!MailboxView::read(&only_reads).unwrap().sends);
    }

    #[test]
    fn what_codescope_cannot_show_is_not_approved() {
        for (key, value) in [
            ("extra", json!(1)),
            ("argv", json!(["rm"])),
            ("sends_at", Value::Null),
            ("sends_at", json!(587)),
            ("sends", json!("yes")),
            ("reads_at", json!("")),
            ("user", json!("ann\u{202e}nna")),
            ("effect", json!("outward")),
        ] {
            let mut odd = form();
            odd[key] = value;
            let shown = ProposalView::read(&odd).unwrap();
            assert!(shown.unreadable && !shown.approvable(), "{odd}");
        }
    }
}
