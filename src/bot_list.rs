//! A list to approve at once: the same change of a connected service, such as ten bookings, with
//! a tick for each. It is a proposal with `items` on an ask; this reads the requests into a table
//! of where they differ, with what is the same in each above it, so all that goes out is on show.
//! See `docs/bots/host-api.md` §5.

use std::sync::Arc;

use codescope_core::Theme;
use codescope_core::time::{secs_until, span};
use gpui::prelude::*;
use gpui::{AnyElement, Context, MouseButton, MouseDownEvent, SharedString, div, px};
use serde_json::Value;

use crate::app::AppShell;
use crate::bot_self::tick_box;
use crate::bots::{LiveHost, now_secs};
use crate::control_room::{chip, quiet_line};
use crate::proposal::{Effect, ProposalView, RequestView, Standing};
use crate::theme;

/// The most items read, and the most text in all of them; the host's own limits stay below.
const ITEMS_MAX: usize = 100;
const TEXT_MAX: usize = 400_000;
/// The most columns the table has; with more, an item is a line of names and values.
const COLUMNS_MAX: usize = 6;

/// A list, read for drawing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ListView {
    /// What the owner calls the service.
    pub service: String,
    /// What is the same in each item: its name and its value.
    pub same: Vec<(String, String)>,
    /// The names of what differs.
    pub columns: Vec<String>,
    /// For each item, its value in each column; `None` where it sends none. A text reads as it
    /// is, also one that could be a number: which of the two a field is, the connection says.
    pub rows: Vec<Vec<Option<String>>>,
}

/// One value of a request: where it is in it, and what it is.
type Leaf = (Vec<String>, String);

impl ListView {
    /// Reads the `items` of a proposal; `None` when one of them holds what this does not know, or
    /// text that hides or turns around.
    pub fn read(items: &Value) -> Option<ListView> {
        let items = items.as_array().filter(|items| (1..=ITEMS_MAX).contains(&items.len()))?;
        let mut requests: Vec<Vec<Leaf>> = Vec::new();
        let mut service: Option<String> = None;
        let mut size = 0;
        for item in items {
            let fields = item.as_object()?;
            if fields.keys().any(|key| !["input", "request"].contains(&key.as_str())) {
                return None;
            }
            let request = fields.get("request")?;
            let view = RequestView::read(request)?;
            if service.get_or_insert_with(|| view.service.clone()) != &view.service {
                return None;
            }
            let leaves = leaves_of(&view, request);
            size += leaves.iter().map(|(at, value)| at.concat().len() + value.len()).sum::<usize>();
            requests.push(leaves);
        }
        if size > TEXT_MAX {
            return None;
        }
        let mut places: Vec<&Vec<String>> = Vec::new();
        for (at, _) in requests.iter().flatten() {
            if !places.contains(&at) {
                places.push(at);
            }
        }
        let value = |request: &Vec<Leaf>, at: &Vec<String>| {
            request.iter().find(|(place, _)| place == at).map(|(_, value)| value.clone())
        };
        let (mut same, mut columns, mut rows) =
            (Vec::new(), Vec::new(), vec![Vec::new(); requests.len()]);
        let mut named: Vec<String> = Vec::new();
        for at in &places {
            let mut name = name_of(at, &places);
            // A last name can still read as the whole of another.
            while named.contains(&name) {
                name = format!("{name} {at:?}");
            }
            named.push(name.clone());
            let values: Vec<Option<String>> = requests.iter().map(|it| value(it, at)).collect();
            match &values[0] {
                Some(first) if values.iter().all(|value| value.as_ref() == Some(first)) => {
                    same.push((name, first.clone()));
                }
                _ => {
                    columns.push(name);
                    rows.iter_mut().zip(values).for_each(|(row, value)| row.push(value));
                }
            }
        }
        Some(ListView { service: service?, same, columns, rows })
    }
}

/// Every value `request` sends, `view` being how it reads.
fn leaves_of(view: &RequestView, request: &Value) -> Vec<Leaf> {
    fn walk(value: &Value, at: &mut Vec<String>, leaves: &mut Vec<Leaf>) {
        let mut each = |key: String, value: &Value| {
            at.push(key);
            walk(value, at, leaves);
            at.pop();
        };
        match value {
            Value::Object(map) if !map.is_empty() => {
                map.iter().for_each(|(key, value)| each(key.clone(), value));
            }
            Value::Array(items) if !items.is_empty() => {
                items.iter().enumerate().for_each(|(i, value)| each((i + 1).to_string(), value));
            }
            Value::String(text) => leaves.push((at.clone(), text.clone())),
            // An empty list or object too, as JSON writes it.
            other => leaves.push((at.clone(), other.to_string())),
        }
    }
    let mut leaves = vec![(vec!["request".to_string()], view.line.clone())];
    let headers = view.headers.iter().filter_map(|header| header.split_once(": "));
    leaves.extend(
        headers.map(|(name, value)| (vec!["header".into(), name.into()], value.to_string())),
    );
    if view.form {
        leaves.push((vec!["sent as".into()], "a form".into()));
    }
    if let Some(body) = request.get("body") {
        walk(body, &mut vec!["body".to_string()], &mut leaves);
    }
    leaves
}

/// What the place `at` is called: its last name, or all of it where another one ends the same.
fn name_of(at: &[String], places: &[&Vec<String>]) -> String {
    let alone = |name: &dyn Fn(&[String]) -> String| {
        let mine = name(at);
        (places.iter().filter(|other| name(other) == mine).count() == 1).then_some(mine)
    };
    let number = |name: &String| name.chars().all(|c| c.is_ascii_digit());
    alone(&|at| at.last().cloned().unwrap_or_default())
        .filter(|name| !number(name))
        .or_else(|| alone(&|at| at.join(" ")))
        .unwrap_or_else(|| format!("{at:?}"))
}

/// What choosing its option does now, with so many of its items ticked.
fn standing(proposal: &ProposalView, ticked: usize, of: usize, now: f64) -> String {
    let until = proposal.valid_until.as_deref().and_then(|until| secs_until(until, now));
    let left = until.filter(|secs| *secs > 0.0).map(span);
    let option = &proposal.option;
    match (&proposal.standing, left) {
        (Standing::Open, None) => {
            format!("Its hour is up: choosing {option} now tells the bot to look again.")
        }
        (Standing::Open, Some(_)) if ticked == 0 => {
            "Nothing is ticked, so there is nothing to approve: choose another option.".to_string()
        }
        (Standing::Open, Some(left)) => {
            let which = match ticked {
                all if all == of => format!("all {of}"),
                some => format!("the {some} of {of} that are ticked"),
            };
            format!("Choosing {option} approves {which}, for another {left}.")
        }
        (Standing::Settled(status), _) => format!("It is {status}."),
        _ => String::new(),
    }
}

impl AppShell {
    /// A list as its ask shows it: what is the same in each item, and each item with its tick.
    pub(crate) fn list_block(
        &self,
        live: &LiveHost,
        ask: &str,
        (proposal, view): (&ProposalView, &ListView),
        sending: bool,
        theme: &Arc<Theme>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (ink, dim, faint) = (theme::ink(theme), theme::ink_dim(theme), theme::text_faint());
        let of = view.rows.len();
        let ticked = live.ticked_items(ask, &proposal.hash, of);
        let open = proposal.approvable() && live.can_approve() && !sending;
        let (word, color) = match proposal.effect {
            Effect::Outward => ("OUTWARD", theme::signal_warn()),
            Effect::Irreversible => ("IRREVERSIBLE", theme::danger()),
            Effect::Change | Effect::Read => ("CHANGE", theme::accent(theme)),
        };
        // What is no value is in the host's own words, and looks it.
        let shown = |value: Option<&String>| {
            let (text, color) = match value.map(String::as_str) {
                None => ("not sent", faint),
                Some("") => ("empty", faint),
                Some(text) => (text, ink),
            };
            div().min_w(px(0.0)).text_color(color).child(SharedString::from(text.to_string()))
        };
        let pair = |name: &str, value: Option<&String>| {
            div()
                .flex()
                .flex_row()
                .gap(px(5.0))
                .text_size(px(12.0))
                .child(div().flex_shrink_0().text_color(faint).child(name.to_string()))
                .child(shown(value))
        };
        let pairs = || div().flex().flex_row().flex_wrap().gap_x(px(16.0)).gap_y(px(3.0));
        let table = view.columns.len() <= COLUMNS_MAX;
        let cells = || div().flex_1().min_w(px(0.0)).flex().flex_row().gap(px(10.0));
        let row = || {
            div().flex().flex_row().items_start().gap(px(8.0)).px(px(6.0)).py(px(4.0))
        };
        let number = |text: String| {
            let width = div().w(px(20.0)).flex_shrink_0().text_color(faint);
            width.text_size(px(12.0)).child(SharedString::from(text))
        };
        let mut items = div().flex().flex_col();
        if table {
            let names = view.columns.iter().map(|name| div().flex_1().child(name.clone()));
            let head = row().child(div().w(px(14.0)).flex_shrink_0()).child(number(String::new()));
            items = items.child(
                head.text_size(px(11.0)).text_color(faint).child(cells().children(names)),
            );
        }
        for (at, values) in view.rows.iter().enumerate() {
            let on = ticked.contains(&(at + 1));
            let line = match table {
                true => {
                    let each = values.iter().map(|value| shown(value.as_ref()).flex_1());
                    cells().text_size(px(12.5)).children(each)
                }
                false => {
                    let named = view.columns.iter().zip(values);
                    let named = named.map(|(name, value)| pair(name, value.as_ref()));
                    pairs().flex_1().min_w(px(0.0)).children(named)
                }
            };
            let id = SharedString::from(format!("list-{}-{ask}-{at}", live.follow));
            items = items.child(
                row()
                    .id(id)
                    .rounded(px(4.0))
                    .child(tick_box(on, theme))
                    .child(number((at + 1).to_string()))
                    .child(line.when(!on, |s| s.opacity(0.45)))
                    .when(open, |s| {
                        let (follow, ask) = (live.follow, ask.to_string());
                        let (hash, key) = (proposal.hash.clone(), (at + 1).to_string());
                        let hover = theme::frost_10(theme);
                        s.cursor_pointer().hover(move |s| s.bg(hover)).on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                                this.tick(follow, &ask, &hash, &key, cx);
                            }),
                        )
                    }),
            );
        }
        let heading = format!(
            "{} · {} × {} on option {}",
            proposal.id, of, proposal.action, proposal.option
        );
        div()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .p(px(10.0))
            .rounded(px(6.0))
            .border_1()
            .border_color(color)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .text_size(px(11.0))
                    .font(theme::font_mono())
                    .text_color(faint)
                    .child(chip(word, color))
                    .child(SharedString::from(heading)),
            )
            .child(quiet_line(
                format!("Asks {}, with your key, once for each that is ticked:", view.service),
                dim,
            ))
            .child(items)
            .when(!view.same.is_empty(), |s| {
                let same = view.same.iter().map(|(name, value)| pair(name, Some(value)));
                s.child(quiet_line("The same in each:", dim)).child(pairs().children(same))
            })
            .child(quiet_line(standing(proposal, ticked.len(), of, now_secs()), dim))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn booking(supplier: &str, amount: f64) -> Value {
        json!({ "input": { "supplier": supplier },
                "request": { "title": "Example Books", "method": "POST",
                             "url": "https://api.books.example/v1/bookings",
                             "headers": { "X-Version": "3" },
                             "body": { "status": "draft", "supplier": supplier,
                                       "lines": [{ "amount": amount }] } } })
    }

    #[test]
    fn a_list_shows_where_its_items_differ_and_once_what_is_the_same() {
        let view = ListView::read(&json!([booking("Oak", 12.5), booking("Beech", 7.0)])).unwrap();
        assert_eq!(view.service, "Example Books");
        let mut cells: Vec<_> = view.columns.iter().cloned().zip(view.rows[1].clone()).collect();
        cells.sort();
        let text = |text: &str| text.to_string();
        assert_eq!(
            cells,
            [(text("amount"), Some(text("7.0"))), (text("supplier"), Some(text("Beech")))]
        );
        let same = |name: &str| view.same.iter().find(|(of, _)| of == name).map(|(_, v)| v.clone());
        assert_eq!(same("request").unwrap(), "POST https://api.books.example/v1/bookings");
        assert_eq!((same("X-Version"), same("status")), (Some(text("3")), Some(text("draft"))));
        assert_eq!(view.same.len(), 3);
    }

    #[test]
    fn a_list_sent_as_a_form_says_so() {
        let mut form = booking("Oak", 12.5);
        form["request"]["form"] = json!(true);
        form["request"]["body"] = json!({ "supplier": "Oak" });
        let view = ListView::read(&json!([form])).unwrap();
        assert!(view.same.contains(&("sent as".into(), "a form".into())), "{:?}", view.same);
    }

    #[test]
    fn what_only_some_items_send_is_a_column_and_the_rest_have_none() {
        let mut paid = booking("Oak", 12.5);
        paid["request"]["body"]["note"] = json!("");
        let view = ListView::read(&json!([paid, booking("Oak", 12.5)])).unwrap();
        assert_eq!(view.columns, ["note"]);
        assert_eq!(view.rows, [vec![Some(String::new())], vec![None]]);
        let mut elsewhere = booking("Oak", 12.5);
        elsewhere["request"]["url"] = json!("https://api.books.example/v1/bookings/7");
        let view = ListView::read(&json!([booking("Oak", 12.5), elsewhere])).unwrap();
        assert_eq!(view.columns, ["request"]);
        let there = "POST https://api.books.example/v1/bookings/7";
        assert_eq!(view.rows[1][0].as_deref(), Some(there));
    }

    #[test]
    fn places_that_end_the_same_have_their_whole_name() {
        let mut two = booking("Oak", 1.0);
        two["request"]["body"]["lines"] = json!([{ "amount": 1 }, { "amount": 2 }]);
        two["request"]["body"]["tags"] = json!(["a"]);
        let view = ListView::read(&json!([two])).unwrap();
        let names: Vec<&str> = view.same.iter().map(|(name, _)| name.as_str()).collect();
        let mut nested = booking("Oak", 1.0);
        nested["request"]["body"] = json!({
            "billing address": { "id": 1 }, "billing": { "address": { "id": 2 } }, "header": 3
        });
        let view = ListView::read(&json!([nested])).unwrap();
        let mut unlike: Vec<&String> = view.same.iter().map(|(name, _)| name).collect();
        let all = unlike.len();
        unlike.sort();
        unlike.dedup();
        assert_eq!((unlike.len(), all), (5, 5), "{unlike:?}");
        let mut odd = booking("Oak", 1.0);
        odd["request"]["body"] =
            json!({ "[\"body\", \"z\"]": 1, "body z": 2, "q": { "z": 3 }, "z": 4 });
        let view = ListView::read(&json!([odd])).unwrap();
        let unlike = view.same.iter().map(|(name, _)| name);
        let unlike: std::collections::BTreeSet<_> = unlike.collect();
        assert_eq!(unlike.len(), view.same.len(), "{unlike:?}");
        // The whole of one place is the last name of another.
        let mut alike = booking("Oak", 1.0);
        alike["request"]["body"] = json!({ "body x 1": "a", "x": ["b"] });
        let view = ListView::read(&json!([alike])).unwrap();
        let alike = view.same.iter().filter(|(name, _)| name == "body x 1").count();
        assert_eq!((view.same.len(), alike), (4, 1), "{:?}", view.same);
        for name in ["body lines 1 amount", "body lines 2 amount", "body tags 1", "supplier"] {
            assert!(names.contains(&name), "{names:?}");
        }
    }

    #[test]
    fn a_list_it_cannot_show_whole_is_none() {
        let good = booking("Oak", 1.0);
        let changed = |change: &dyn Fn(&mut Value)| {
            let mut item = good.clone();
            change(&mut item);
            ListView::read(&json!([good, item]))
        };
        assert!(changed(&|_| {}).is_some());
        assert!(changed(&|it| it["more"] = json!(1)).is_none());
        assert!(changed(&|it| it["request"]["more"] = json!(1)).is_none());
        assert!(changed(&|it| it["request"]["title"] = json!("Other Books")).is_none());
        assert!(changed(&|it| it["request"]["body"]["supplier"] = json!("a\u{202e}b")).is_none());
        let long = json!("a".repeat(TEXT_MAX / 2 + 1));
        let item = |text: &Value| {
            let mut item = good.clone();
            item["request"]["body"]["supplier"] = text.clone();
            item
        };
        assert!(ListView::read(&json!([item(&long)])).is_some());
        assert!(ListView::read(&json!([item(&long), item(&long)])).is_none());
        assert!(ListView::read(&json!([])).is_none() && ListView::read(&json!("x")).is_none());
    }

    #[test]
    fn its_last_line_says_how_many_go_out() {
        let proposal = ProposalView::read(&json!({
            "id": "p_3", "hash": "sha256:ab", "status": "open", "option": "A",
            "action": "books.draft-booking", "effect": "change", "commits": { "bots": null },
            "valid_until": "1970-01-01T01:00:00Z",
            "items": [booking("Oak", 1.0), booking("Elm", 2.0)]
        }))
        .unwrap();
        assert!(proposal.approvable() && !proposal.command_shown() && !proposal.editable());
        assert_eq!(standing(&proposal, 2, 2, 0.0), "Choosing A approves all 2, for another 1 h.");
        assert!(standing(&proposal, 1, 2, 0.0).contains("approves the 1 of 2 that are ticked"));
        assert!(standing(&proposal, 0, 2, 0.0).contains("nothing to approve"));
        assert!(standing(&proposal, 2, 2, 7200.0).contains("look again"));
    }
}
