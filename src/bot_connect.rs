//! The form that connects a service (`docs/bots/new-bot.md` §8.1): where it goes, what the bot may
//! read and change there, and where its key goes. It is the `~connect` proposal on an ask; this
//! reads it and draws it. The key is typed in the dialog that its option opens.

use std::sync::Arc;

use codescope_bots_proto::hides;
use codescope_core::Theme;
use codescope_core::time::{secs_until, span};
use gpui::prelude::FluentBuilder as _;
use gpui::{AnyElement, IntoElement, ParentElement, SharedString, Styled, div, px};
use serde_json::Value;

use crate::control_room::{chip, label, quiet_line};
use crate::proposal::{ProposalView, Standing};
use crate::theme;

/// The action of such a proposal.
pub(crate) const ACTION: &str = "~connect";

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
    "url",
    "headers",
    "requests",
    "key",
    "sources",
    "again",
    "commits",
    // On every proposal of an ask, absent or empty here.
    "input",
    "argv",
];
const REQUEST_KEYS: [&str; 9] =
    ["id", "what", "effect", "asks", "input", "tried_with", "body", "form", "same"];
/// The most a form may hold to be drawn whole; what a host makes stays far below it.
pub(crate) const BYTES_MAX: usize = 200_000;
const REQUESTS_MAX: usize = 60;
pub(crate) const HASH_MAX: usize = 100;

/// A request the bot may make.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AskedView {
    /// `books.suppliers`, as the bot calls it.
    pub id: String,
    /// What it is for, as the service's pages put it.
    pub what: String,
    /// All that goes out: `GET /suppliers?search={name}`, and the body under it.
    pub sends: String,
    /// What the host says of it.
    pub says: String,
}

/// A `~connect` proposal, read for drawing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ConnectView {
    pub title: String,
    pub url: String,
    pub bot: String,
    /// Headers that go with each request, `X-Version: 3`.
    pub headers: Vec<String>,
    pub reads: Vec<AskedView>,
    pub changes: Vec<AskedView>,
    /// Where the key goes, and where it is made; none for a service that asks for none.
    pub key: Option<(String, String)>,
    /// Whose pages were read for it.
    pub sources: Vec<String>,
    /// A form for it was approved before, with a key the host may still have.
    pub again: bool,
}

impl ConnectView {
    /// Reads `data`; `None` when it holds what CodeScope does not know or cannot show.
    pub fn read(data: &Value) -> Option<ConnectView> {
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
        let (mut reads, mut changes) = (Vec::new(), Vec::new());
        let requests = data["requests"].as_array()?;
        if requests.is_empty() || requests.len() > REQUESTS_MAX {
            return None;
        }
        for request in requests {
            if !only(request, &REQUEST_KEYS) {
                return None;
            }
            let one = asked(request)?;
            if request["effect"] == "read" { reads.push(one) } else { changes.push(one) }
        }
        let key = match &data["key"] {
            Value::Null => None,
            key if only(key, &["goes", "help"]) => {
                Some((key["goes"].as_str()?.to_string(), key["help"].as_str()?.to_string()))
            }
            _ => return None,
        };
        let headers = data["headers"].as_object()?.iter();
        let headers = headers.map(|(name, value)| Some(format!("{name}: {}", value.as_str()?)));
        let sources = data["sources"].as_array()?.iter();
        Some(ConnectView {
            title: words("title")?.to_string(),
            url: words("url")?.to_string(),
            bot: words("bot_name")?.to_string(),
            headers: headers.collect::<Option<_>>()?,
            reads,
            changes,
            key,
            sources: sources.map(|one| one.as_str().map(str::to_string)).collect::<Option<_>>()?,
            again: data["again"].as_bool()?,
        })
    }
}

/// Whether `value` is an object with no key but `keys`.
pub(crate) fn only(value: &Value, keys: &[&str]) -> bool {
    value.as_object().is_some_and(|has| has.keys().all(|key| keys.contains(&key.as_str())))
}

pub(crate) fn empty(value: &Value) -> bool {
    match value {
        Value::Null => true,
        Value::Array(list) => list.is_empty(),
        Value::Object(fields) => fields.is_empty(),
        _ => false,
    }
}

/// Whether nothing in `data` hides or turns text; counts what it holds.
pub(crate) fn shows(data: &Value, bytes: &mut usize) -> bool {
    match data {
        Value::String(text) => {
            *bytes += text.len();
            !text.chars().any(hides)
        }
        Value::Array(list) => list.iter().all(|one| shows(one, bytes)),
        Value::Object(fields) => fields.iter().all(|(key, one)| {
            *bytes += key.len();
            !key.chars().any(hides) && shows(one, bytes)
        }),
        _ => true,
    }
}

fn asked(data: &Value) -> Option<AskedView> {
    let text = |key: &str| data[key].as_str().filter(|text| !text.is_empty());
    let effect = text("effect")?;
    let mut sends = text("asks")?.to_string();
    if !data["body"].is_null() {
        let body = serde_json::to_string_pretty(&data["body"]).ok()?;
        let how = if data["form"] == true { "as a form, " } else { "" };
        sends.push_str(&format!("\n{how}{body}"));
    }
    let mut says = match effect {
        "read" => "It changes nothing.".to_string(),
        "change" => "It asks you first, each time.".to_string(),
        "outward" => "It reaches other people. It asks you first, each time.".to_string(),
        "irreversible" => "It can't be undone. It asks you first, each time.".to_string(),
        _ => return None,
    };
    let takes = data["input"].as_str()?;
    says.push_str(&format!(" The bot fills in: {takes}."));
    match &data["same"] {
        Value::Null => {}
        same => {
            let same = same.as_array()?.iter().map(Value::as_str).collect::<Option<Vec<_>>>()?;
            says.push_str(&format!(" The same {} goes out once.", same.join(" and ")));
        }
    }
    match &data["tried_with"] {
        Value::Null => {}
        Value::Object(with) => {
            let with = with.iter().map(|(name, value)| match value {
                Value::String(text) => format!("{name} {text:?}"),
                other => format!("{name} {other}"),
            });
            let with = with.collect::<Vec<_>>().join(", ");
            says.push_str(&format!(" The host tries it with {with}."));
        }
        _ => return None,
    }
    Some(AskedView {
        id: text("id")?.to_string(),
        what: text("what")?.to_string(),
        sends,
        says,
    })
}

/// What choosing its option does now, or why that does nothing.
fn standing(proposal: &ProposalView, view: &ConnectView, now: f64) -> String {
    let until = proposal.valid_until.as_deref().and_then(|until| secs_until(until, now));
    let left = until.filter(|secs| *secs > 0.0).map(span);
    let option = &proposal.option;
    match (&proposal.standing, left) {
        (Standing::Open, None) => "Its time is up: ask the bot to connect it again.".to_string(),
        (Standing::Open, Some(left)) => {
            let does = match view.key {
                Some(_) => format!("Choosing {option} asks for the key. The host tries"),
                None => format!("Choosing {option} has the host try"),
            };
            format!(
                "{does} the reads first, and connects {} only when they work. You can for \
                 another {left}.",
                view.title
            )
        }
        (Standing::Settled(status), _) if status == "applying" => {
            "The host is trying it now.".to_string()
        }
        (Standing::Settled(status), _) => format!("It is {status}."),
        _ => String::new(),
    }
}

/// The form of `proposal`, drawn whole.
pub(crate) fn connect_block(
    proposal: &ProposalView,
    view: &ConnectView,
    now: f64,
    theme: &Arc<Theme>,
) -> AnyElement {
    let (ink, dim) = (theme::ink(theme), theme::ink_dim(theme));
    let part =
        |title: &'static str| div().flex().flex_col().gap(px(4.0)).child(label(title, None));
    // What came from the service's pages stands in a box, so it can't pass for the card's words.
    let boxed = || {
        div().flex().flex_col().gap(px(2.0)).p(px(8.0)).rounded(px(4.0)).bg(theme::canvas(theme))
    };
    let mono = |text: &str| {
        let text = SharedString::from(text.to_string());
        div().text_size(px(11.5)).font(theme::font_mono()).text_color(dim).child(text)
    };
    let each = |title: &'static str, requests: &[AskedView]| {
        (!requests.is_empty()).then(|| {
            part(title).children(requests.iter().map(|one| {
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .pb(px(4.0))
                    .child(quiet_line(one.id.clone(), ink))
                    .child(
                        boxed().child(quiet_line(one.what.clone(), ink)).child(mono(&one.sends)),
                    )
                    .child(quiet_line(one.says.clone(), dim))
            }))
        })
    };
    let key = match &view.key {
        Some((goes, help)) => part("KEY")
            .child(quiet_line("Only the host gets it; the bot never sees it. It goes as:", ink))
            .child(boxed().child(mono(goes)))
            .when(!help.is_empty(), |s| {
                s.child(quiet_line("Where you make one, by the service's pages:", ink))
                    .child(boxed().child(quiet_line(help.clone(), ink)))
            }),
        None => part("KEY").child(quiet_line("This service asks for none.", ink)),
    };
    let address = boxed().child(mono(&view.url)).children(view.headers.iter().map(|h| mono(h)));
    let sources = (!view.sources.is_empty()).then(|| {
        quiet_line(format!("The host read pages of {}.", view.sources.join(", ")), dim)
    });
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
                .child(chip("CONNECT", theme::accent(theme)))
                .child(
                    div()
                        .text_size(px(14.0))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(ink)
                        .child(SharedString::from(view.title.clone())),
                ),
        )
        .child(
            part("ADDRESS")
                .child(address)
                .child(quiet_line(format!("{} reaches nothing else there.", view.bot), dim))
                .children(sources),
        )
        .children(each("IT READS", &view.reads))
        .children(each("IT CHANGES", &view.changes))
        .child(key)
        .child(
            quiet_line(standing(proposal, view, now), dim)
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

    fn books() -> Value {
        json!({
            "id": "p_1", "hash": "sha256:ab", "status": "open", "option": "A",
            "action": "~connect", "effect": "change", "bot": "penny", "bot_name": "Penny",
            "name": "books", "title": "Example Books", "url": "https://api.books.example/v1",
            "headers": { "X-Version": "3" }, "sources": ["docs.books.example"], "again": false,
            "commits": { "bots": "1a2b" }, "valid_until": "2027-01-01T00:00:00Z",
            "key": { "goes": "Authorization: Bearer <key>", "help": "Settings, API." },
            "requests": [
                { "id": "books.suppliers", "what": "Suppliers by name", "effect": "read",
                  "asks": "GET /suppliers?search={name}", "input": "name; name one line",
                  "tried_with": { "name": "a" } },
                { "id": "books.draft", "what": "Makes a draft", "effect": "change",
                  "asks": "POST /bookings", "input": "supplier; supplier one line",
                  "body": { "supplier": "{supplier}" }, "form": false, "same": ["supplier"] }
            ]
        })
    }

    #[test]
    fn a_form_says_where_it_goes_what_it_does_and_where_the_key_goes() {
        let view = ConnectView::read(&books()).unwrap();
        assert_eq!(view.url, "https://api.books.example/v1");
        assert_eq!(view.headers, ["X-Version: 3"]);
        assert_eq!(view.reads[0].sends, "GET /suppliers?search={name}");
        assert!(view.reads[0].says.contains("The host tries it with name \"a\"."));
        assert!(view.changes[0].sends.contains("\"supplier\": \"{supplier}\""));
        assert!(view.changes[0].says.contains("asks you first"), "{}", view.changes[0].says);
        assert!(view.changes[0].says.ends_with("The same supplier goes out once."));
        assert_eq!(view.key.unwrap().0, "Authorization: Bearer <key>");
        let shown = ProposalView::read(&books()).unwrap();
        assert!(shown.approvable() && !shown.editable() && !shown.command_shown());
    }

    #[test]
    fn what_codescope_cannot_show_is_not_approved() {
        let with = |pointer: &str, value: Value| {
            let mut data = books();
            let (at, name) = pointer.rsplit_once('/').unwrap();
            data.pointer_mut(at).unwrap()[name] = value;
            data
        };
        for odd in [
            with("/extra", json!(1)),
            with("/argv", json!(["rm"])),
            with("/requests", json!([])),
            with("/requests/0/more", json!("x")),
            with("/requests/0/effect", json!("other")),
            with("/requests/0/what", json!("Reads\u{202e}sdaer")),
            with("/key/more", json!("x")),
            with("/key", json!("typed")),
            with("/headers", json!({ "X": 1 })),
            with("/effect", json!("read")),
        ] {
            assert_eq!(ConnectView::read(&odd), None, "{odd}");
            let shown = ProposalView::read(&odd).unwrap();
            assert!(shown.unreadable && !shown.approvable(), "{odd}");
        }
        assert!(ConnectView::read(&with("/key", Value::Null)).unwrap().key.is_none());
    }
}
