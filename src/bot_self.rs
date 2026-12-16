//! Who a bot proposes to be (`docs/bots/new-bot.md` §3): its soul, when it wakes, its skills and
//! the rights it asks for, each with a tick of its own. It is the `~self` proposal on an ask;
//! this reads it, compares it with what the bot is now, and draws it.

use std::collections::BTreeSet;
use std::sync::Arc;

use codescope_core::Theme;
use codescope_core::time::{secs_until, span};
use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, Context, InteractiveElement, IntoElement, MouseButton, MouseDownEvent,
    ParentElement, SharedString, Styled, div, px,
};
use serde_json::Value;

use crate::app::AppShell;
use crate::bots::{LiveHost, now_secs};
use crate::control_room::{chip, label, quiet_line};
use crate::proposal::{ProposalView, Standing};
use crate::theme;

/// The action of such a proposal.
pub(crate) const ACTION: &str = "~self";

/// What CodeScope knows in it; one that holds more is not approved, as it would not show that.
const KEYS: [&str; 24] = [
    "id",
    "hash",
    "status",
    "option",
    "action",
    "effect",
    "valid_until",
    "bot",
    "name",
    "new",
    "purpose",
    "soul",
    "skills",
    "watches",
    "rights",
    "drops",
    "not_possible",
    "was",
    "commits",
    // What the host writes and checks it against; the rest says the same in words.
    "config",
    "base",
    "drop_files",
    // On every proposal of an ask, absent or empty here.
    "input",
    "argv",
];
/// What it knows in a watch, for the same reason.
const WATCH_KEYS: [&str; 11] = [
    "id",
    "kind",
    "prompt",
    "schedule",
    "on",
    "case",
    "priority",
    "paused",
    "precheck",
    "wake",
    "reopen_within",
];
/// What it knows in a right.
const RIGHT_KEYS: [&str; 8] =
    ["key", "kind", "name", "says", "effect", "policy", "rules", "event"];
/// Past this many pairs of lines two texts are not compared, and the new one is shown whole.
const COMPARED_MAX: usize = 400_000;
/// The lines around a change that its comparison shows.
const CONTEXT: usize = 1;

/// A text of the bot's, as it will be.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Text {
    /// One it did not have, whole.
    New(String),
    /// What changes in the one it has.
    Changed(Vec<Change>),
}

/// A line of a comparison.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Change {
    Same(String),
    Added(String),
    Removed(String),
    /// Lines that stay are left out here.
    Gap,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SkillView {
    pub name: String,
    pub text: Text,
}

/// A watch that comes, or changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WakeView {
    /// `weekdays at 07:00 (Europe/Amsterdam) — about 22 times a month`.
    pub when: String,
    /// When it was, where that changes.
    pub was: Option<String>,
    /// What the bot is told then.
    pub prompt: String,
    /// What it was told, where that changes.
    pub prompt_was: Option<String>,
    /// It comes only with a right that is ticked.
    pub needs_right: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RightView {
    /// What an approval names it by.
    pub key: String,
    /// `read: docker-ps`.
    pub title: String,
    /// What it lets the bot do.
    pub says: String,
}

/// A `~self` proposal, read for drawing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SelfView {
    pub name: String,
    /// The bot's first: it has no soul yet.
    pub new: bool,
    pub purpose: Option<String>,
    pub purpose_was: Option<String>,
    pub soul: Option<Text>,
    pub wakes: Vec<WakeView>,
    /// How many of its watches stay as they are.
    pub wakes_stay: usize,
    pub skills: Vec<SkillView>,
    pub rights: Vec<RightView>,
    pub drops: Vec<String>,
    pub not_possible: Vec<String>,
}

impl SelfView {
    /// Reads `data`; `None` when it holds what CodeScope does not know or cannot show.
    pub fn read(data: &Value) -> Option<SelfView> {
        let fields = data.as_object()?;
        if fields.keys().any(|key| !KEYS.contains(&key.as_str())) {
            return None;
        }
        // It runs nothing: a command beside it would go unseen.
        let empty = |key: &str| match &data[key] {
            Value::Null => true,
            Value::Array(list) => list.is_empty(),
            Value::Object(fields) => fields.is_empty(),
            _ => false,
        };
        if !empty("argv") || !empty("input") {
            return None;
        }
        let rights = each(&data["rights"])?.iter().map(right).collect::<Option<Vec<_>>>()?;
        let keys: BTreeSet<&str> = rights.iter().map(|right| right.key.as_str()).collect();
        if keys.len() != rights.len() {
            return None;
        }
        let (mut wakes, mut wakes_stay) = (Vec::new(), 0);
        for one in each(&data["watches"])? {
            let (watch, was) = (&one["watch"], &one["was"]);
            if watch == was {
                wakes_stay += 1;
                continue;
            }
            let needs_right = match &one["right"] {
                Value::Null => false,
                Value::String(right) if keys.contains(right.as_str()) => true,
                _ => return None,
            };
            let prompt = watch["prompt"].as_str()?.to_string();
            let now = when(watch, None)?;
            let before = if was.is_null() { None } else { Some(when(was, None)?) };
            wakes.push(WakeView {
                when: when(watch, one["a_month"].as_u64())?,
                was: before.filter(|before| *before != now),
                prompt_was: optional(&was["prompt"])?.filter(|before| *before != prompt),
                prompt,
                needs_right,
            });
        }
        let skills = each(&data["skills"])?.iter().map(|skill| {
            let name = skill["name"].as_str()?.to_string();
            let text = compared(data["was"]["skills"][&name].as_str(), skill["text"].as_str()?);
            Some(SkillView { name, text })
        });
        Some(SelfView {
            name: data["name"].as_str()?.to_string(),
            new: data["new"].as_bool()?,
            purpose: optional(&data["purpose"])?,
            purpose_was: optional(&data["was"]["purpose"])?,
            soul: optional(&data["soul"])?
                .map(|soul| compared(data["was"]["soul"].as_str(), &soul)),
            wakes,
            wakes_stay,
            skills: skills.collect::<Option<Vec<_>>>()?,
            rights,
            drops: lines(&data["drops"])?,
            not_possible: lines(&data["not_possible"])?,
        })
    }
}

/// The items of a list, none for one that is not there; `None` for what is no list.
fn each(value: &Value) -> Option<&[Value]> {
    match value {
        Value::Null => Some(&[]),
        Value::Array(list) => Some(list),
        _ => None,
    }
}

fn lines(value: &Value) -> Option<Vec<String>> {
    each(value)?.iter().map(|line| line.as_str().map(str::to_string)).collect()
}

/// A text that may be absent; `None` for what is no text.
fn optional(value: &Value) -> Option<Option<String>> {
    match value {
        Value::Null => Some(None),
        Value::String(text) => Some(Some(text.clone())),
        _ => None,
    }
}

fn right(data: &Value) -> Option<RightView> {
    if data.as_object()?.keys().any(|key| !RIGHT_KEYS.contains(&key.as_str())) {
        return None;
    }
    let text = |key: &str| data[key].as_str().filter(|text| !text.is_empty());
    let name = text("name")?;
    let (title, says) = match text("kind")? {
        "read" => (format!("read: {name}"), text("says")?.to_string()),
        "server" => (format!("server: {name}"), text("says")?.to_string()),
        "web" => (format!("web address: {name}"), text("says")?.to_string()),
        "event" => ("be woken".to_string(), text("says")?.to_string()),
        "action" => {
            let says = text("says")?.trim_end_matches('.');
            (format!("action: {name}"), format!("{says}. {}.", policy_text(data)?))
        }
        _ => return None,
    };
    Some(RightView { key: text("key")?.to_string(), title, says })
}

/// When an action asks the owner, with each rule that differs; `None` for a policy or a rule that
/// CodeScope cannot read.
fn policy_text(data: &Value) -> Option<String> {
    let does = |policy: &Value| match policy.as_str()? {
        "ask" => Some("it asks you first"),
        "auto" => Some("it runs without asking you"),
        "never" => Some("it never runs"),
        _ => None,
    };
    let default = does(&data["policy"])?;
    let rules = each(&data["rules"])?;
    if rules.is_empty() {
        let each_time = if data["policy"] == "ask" { ", each time" } else { "" };
        return Some(format!("{}{each_time}", default.replacen("it", "It", 1)));
    }
    let mut said = Vec::new();
    for rule in rules {
        if rule.as_object()?.keys().any(|key| key != "when" && key != "policy") {
            return None;
        }
        let when = rule["when"].as_object()?.iter().map(|(input, values)| {
            Some(format!("{input} {}", lines(values)?.join(" or ")))
        });
        let when = when.collect::<Option<Vec<_>>>()?.join(" and ");
        said.push(format!("with {when} {}", does(&rule["policy"])?));
    }
    Some(format!("{}; otherwise {default}", said.join("; ").replacen("with", "With", 1)))
}

/// When `watch` wakes its bot, in words; `None` for one that CodeScope cannot read.
fn when(watch: &Value, a_month: Option<u64>) -> Option<String> {
    if watch.as_object()?.keys().any(|key| !WATCH_KEYS.contains(&key.as_str())) {
        return None;
    }
    let mut said = match (&watch["schedule"], &watch["on"]) {
        (Value::Object(schedule), Value::Null) => {
            let cron = schedule.get("cron")?.as_str()?;
            format!("{} ({})", cron_text(cron), schedule.get("tz")?.as_str()?)
        }
        (Value::Null, Value::Object(on)) => {
            let connector = on.get("connector")?.as_str()?;
            let event = match on.get("kind") {
                None | Some(Value::Null) => format!("at every event of {connector}"),
                Some(kind) => format!("at {} of {connector}", kind.as_str()?),
            };
            let joins = watch["case"].as_str() == Some("attach");
            if joins { format!("{event}, on a case that is open already") } else { event }
        }
        _ => return None,
    };
    if let Some(times) = a_month {
        let times_word = if times == 1 { "time" } else { "times" };
        said.push_str(&format!(" — about {times} {times_word} a month"));
    }
    if let Some(priority) = watch["priority"].as_str() {
        said.push_str(&format!(" · {priority}"));
    }
    if !watch["precheck"].is_null() {
        said.push_str(" · when its check finds something");
    }
    if watch["wake"].as_bool() == Some(false) {
        said.push_str(" · noted on a case, without waking it");
    }
    if watch["paused"].as_bool() == Some(true) {
        said.push_str(" · paused");
    }
    Some(said)
}

/// `0 7 * * 1-5` as `weekdays at 07:00`; a cron with more to it as it is written.
fn cron_text(cron: &str) -> String {
    let written = || format!("by the cron {cron}");
    let fields: Vec<&str> = cron.split_whitespace().collect();
    let [minute, hours, "*", "*", days] = fields.as_slice() else {
        return written();
    };
    let Ok(minute) = minute.parse::<u32>() else {
        return written();
    };
    const NAMES: [&str; 8] =
        ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday", "Sunday"];
    let days = match *days {
        "*" | "0-6" | "1-7" => "every day".to_string(),
        "1-5" => "weekdays".to_string(),
        "0,6" | "6,0" | "6,7" | "6-7" => "weekends".to_string(),
        days => {
            let named = days.split(',').map(|day| NAMES.get(day.parse::<usize>().ok()?).copied());
            match named.collect::<Option<Vec<_>>>() {
                Some(named) => format!("every {}", listed(&named)),
                None => return written(),
            }
        }
    };
    if *hours == "*" {
        return format!("{days}, every hour at {minute} past");
    }
    let times = hours.split(',').map(|hour| {
        let hour = hour.parse::<u32>().ok()?;
        Some(format!("{hour:02}:{minute:02}"))
    });
    match times.collect::<Option<Vec<_>>>() {
        Some(times) => format!("{days} at {}", listed(&times)),
        None => written(),
    }
}

/// `a`, `a and b`, `a, b and c`.
fn listed<T: AsRef<str>>(all: &[T]) -> String {
    let all: Vec<&str> = all.iter().map(AsRef::as_ref).collect();
    match all.split_last() {
        Some((last, [])) => (*last).to_string(),
        Some((last, before)) => format!("{} and {last}", before.join(", ")),
        None => String::new(),
    }
}

/// `now` whole when there `was` none, and otherwise the lines that differ, each with the line
/// around it.
fn compared(was: Option<&str>, now: &str) -> Text {
    let Some(was) = was else {
        return Text::New(now.to_string());
    };
    let (old, new): (Vec<&str>, Vec<&str>) = (was.lines().collect(), now.lines().collect());
    if old.len().saturating_mul(new.len()) > COMPARED_MAX {
        return Text::New(now.to_string());
    }
    // `same[i][j]`: how many lines `old[i..]` and `new[j..]` have in common, in order.
    let width = new.len() + 1;
    let mut same = vec![0u32; (old.len() + 1) * width];
    for i in (0..old.len()).rev() {
        for j in (0..new.len()).rev() {
            same[i * width + j] = if old[i] == new[j] {
                same[(i + 1) * width + j + 1] + 1
            } else {
                same[(i + 1) * width + j].max(same[i * width + j + 1])
            };
        }
    }
    let (mut i, mut j, mut all) = (0, 0, Vec::new());
    while i < old.len() || j < new.len() {
        if i < old.len() && j < new.len() && old[i] == new[j] {
            all.push(Change::Same(old[i].to_string()));
            (i, j) = (i + 1, j + 1);
        } else if j == new.len()
            || (i < old.len() && same[(i + 1) * width + j] >= same[i * width + j + 1])
        {
            all.push(Change::Removed(old[i].to_string()));
            i += 1;
        } else {
            all.push(Change::Added(new[j].to_string()));
            j += 1;
        }
    }
    let changed: Vec<bool> = all.iter().map(|line| !matches!(line, Change::Same(_))).collect();
    let near = |at: usize| {
        let to = (at + CONTEXT + 1).min(changed.len());
        changed[at.saturating_sub(CONTEXT)..to].contains(&true)
    };
    let mut shown: Vec<Change> = Vec::new();
    for (at, line) in all.into_iter().enumerate() {
        if near(at) {
            shown.push(line);
        } else if shown.last() != Some(&Change::Gap) {
            shown.push(Change::Gap);
        }
    }
    Text::Changed(shown)
}

impl AppShell {
    /// A `~self` proposal as its ask shows it: what the bot will be, and the rights to tick.
    pub(crate) fn self_block(
        &self,
        live: &LiveHost,
        ask: &str,
        (proposal, view): (&ProposalView, &SelfView),
        sending: bool,
        theme: &Arc<Theme>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (ink, dim) = (theme::ink(theme), theme::ink_dim(theme));
        let part = |title: &'static str| {
            div().flex().flex_col().gap(px(4.0)).child(label(title, None))
        };
        let mut block = div()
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
                    .child(chip(if view.new { "NEW BOT" } else { "CHANGE" }, theme::accent(theme)))
                    .child(
                        div()
                            .text_size(px(14.0))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(ink)
                            .child(SharedString::from(view.name.clone())),
                    ),
            );
        if let Some(purpose) = &view.purpose {
            let was = view.purpose_was.as_ref().filter(|_| !view.new);
            block = block.child(
                part("WHAT I AM FOR")
                    .child(quiet_line(purpose.clone(), ink))
                    .children(was.map(|was| quiet_line(format!("Was: {was}"), dim))),
            );
        }
        if let Some(soul) = &view.soul {
            block = block.child(part("WHO I AM").child(text_box(soul, theme)));
        }
        if !view.wakes.is_empty() || view.wakes_stay > 0 {
            let mut wakes = part("WHEN I WAKE");
            for wake in &view.wakes {
                let needs = if wake.needs_right { " · only with its tick below" } else { "" };
                wakes = wakes
                    .child(quiet_line(format!("{}{needs}", wake.when), ink))
                    .children(wake.was.as_ref().map(|was| quiet_line(format!("Was: {was}"), dim)))
                    .child(quiet_line(wake.prompt.clone(), dim).pl(px(12.0)))
                    .children(wake.prompt_was.as_ref().map(|was| {
                        quiet_line(format!("Was: {was}"), theme::text_faint()).pl(px(12.0))
                    }));
            }
            let stay = match view.wakes_stay {
                0 => None,
                _ if view.wakes.is_empty() => Some("As it does now.".to_string()),
                1 => Some("One other stays as it is.".to_string()),
                stay => Some(format!("{stay} others stay as they are.")),
            };
            block = block.child(wakes.children(stay.map(|stay| quiet_line(stay, dim))));
        }
        if !view.skills.is_empty() {
            let mut skills = part("WHAT I CAN DO");
            for skill in &view.skills {
                skills = skills
                    .child(quiet_line(format!("skill: {}", skill.name), ink))
                    .child(text_box(&skill.text, theme));
            }
            block = block.child(skills);
        }
        if !view.drops.is_empty() {
            let drops = view.drops.iter().map(|drop| quiet_line(drop.replace(':', ": "), ink));
            block = block.child(part("WHAT I GIVE UP").children(drops));
        }
        if !view.rights.is_empty() {
            let ticked = live.ticked(ask, &proposal.hash);
            let open = proposal.approvable() && live.can_approve() && !sending;
            let mut rights = part("I WOULD LIKE TO REACH");
            for (at, right) in view.rights.iter().enumerate() {
                let on = ticked.contains(&right.key);
                let id = format!("self-right-{}-{ask}-{at}", live.follow);
                rights = rights.child(right_row(id, right, on, theme).when(open, |s| {
                    let (follow, ask) = (live.follow, ask.to_string());
                    let (hash, key) = (proposal.hash.clone(), right.key.clone());
                    let hover = theme::frost_10(theme);
                    s.cursor_pointer().hover(move |s| s.bg(hover)).on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                            this.tick_right(follow, &ask, &hash, &key, cx);
                        }),
                    )
                }));
            }
            block = block.child(rights);
        }
        if !view.not_possible.is_empty() {
            let lines = view.not_possible.iter().map(|line| quiet_line(line.clone(), dim));
            block = block.child(part("NOT POSSIBLE YET").children(lines));
        }
        let said = standing(proposal, view, live.ticked(ask, &proposal.hash).len(), now_secs());
        block.child(quiet_line(said, dim)).into_any_element()
    }
}

/// What choosing its option does now, or why that does nothing.
fn standing(proposal: &ProposalView, view: &SelfView, ticked: usize, now: f64) -> String {
    let until = proposal.valid_until.as_deref().and_then(|until| secs_until(until, now));
    let left = until.filter(|secs| *secs > 0.0).map(span);
    let option = &proposal.option;
    match (&proposal.standing, left) {
        (Standing::Open, None) => {
            format!("Its time is up: choosing {option} now tells the bot to look again.")
        }
        (Standing::Open, Some(left)) => {
            let rights = match (view.rights.len(), ticked) {
                (0, _) => "It asks for no right it doesn't have.".to_string(),
                (_, 0) if view.new => "Nothing is ticked: it can reach nothing.".to_string(),
                (_, 0) => "Nothing is ticked: it gets no new right.".to_string(),
                (all, ticked) => format!("It gets {ticked} of the {all} rights it asks for."),
            };
            format!("{rights} Choosing {option} makes it exactly this; you can for another {left}.")
        }
        (Standing::Settled(status), _) if status == "applying" => {
            "The host is making it now.".to_string()
        }
        (Standing::Settled(status), _) => format!("It is {status}."),
        _ => String::new(),
    }
}

fn right_row(
    id: String,
    right: &RightView,
    on: bool,
    theme: &Arc<Theme>,
) -> gpui::Stateful<gpui::Div> {
    let accent = theme::accent(theme);
    let tick = div()
        .flex_shrink_0()
        .mt(px(2.0))
        .size(px(14.0))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(3.0))
        .border_1()
        .border_color(if on { accent } else { theme::ink_dim(theme) })
        .when(on, |s| s.bg(accent))
        .text_size(px(10.0))
        .text_color(theme::canvas(theme))
        .children(on.then_some("✓"));
    div()
        .id(SharedString::from(id))
        .flex()
        .flex_row()
        .items_start()
        .gap(px(8.0))
        .px(px(6.0))
        .py(px(4.0))
        .rounded(px(4.0))
        .child(tick)
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w(px(0.0))
                .child(quiet_line(right.title.clone(), theme::ink(theme)))
                .child(quiet_line(right.says.clone(), theme::ink_dim(theme))),
        )
}

/// A text whole, or line by line where it changes, as it is written: rendered as Markdown it
/// could hide some of what is approved.
fn text_box(text: &Text, theme: &Arc<Theme>) -> gpui::Div {
    let frame = div()
        .flex()
        .flex_col()
        .p(px(8.0))
        .rounded(px(4.0))
        .bg(theme::canvas(theme))
        .text_size(px(12.5))
        .text_color(theme::ink(theme));
    match text {
        Text::New(text) => frame.child(SharedString::from(text.trim_end().to_string())),
        Text::Changed(changes) if changes.iter().all(|line| *line == Change::Gap) => {
            frame.child(quiet_line("It stays as it is.", theme::ink_dim(theme)))
        }
        Text::Changed(changes) => frame.children(changes.iter().map(|line| {
            let (sign, text, color) = match line {
                Change::Same(text) => (" ", text.as_str(), theme::ink_dim(theme)),
                Change::Added(text) => ("+", text.as_str(), theme::signal_ok()),
                Change::Removed(text) => ("−", text.as_str(), theme::danger()),
                Change::Gap => ("", "…", theme::text_faint()),
            };
            div()
                .flex()
                .flex_row()
                .gap(px(6.0))
                .text_color(color)
                .child(div().w(px(10.0)).flex_shrink_0().child(sign))
                .child(div().flex_1().min_w(px(0.0)).child(SharedString::from(text.to_string())))
        })),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn herald() -> Value {
        json!({
            "id": "p_1", "hash": "sha256:ab", "status": "open", "option": "A", "action": "~self",
            "effect": "change", "bot": "herald", "name": "Herald", "new": true,
            "purpose": "Tells the news.", "soul": "# Herald\n\nI tell the news.\n",
            "skills": [{ "name": "write", "for": "When it is morning",
                         "text": "# When it is morning\n" }],
            "watches": [
                { "watch": { "id": "morning", "kind": "chat", "prompt": "Tell it.",
                             "schedule": { "cron": "0 7 * * 1-5", "tz": "Europe/Amsterdam" } },
                  "was": null, "a_month": 22 },
                { "watch": { "id": "down", "kind": "incident", "prompt": "Say so.",
                             "case": "open",
                             "on": { "connector": "kuma", "kind": "monitor.down" } },
                  "was": null, "right": "event:kuma/monitor.down" }
            ],
            "rights": [
                { "key": "read:docker-ps", "kind": "read", "name": "docker-ps",
                  "says": "ssh {host} docker ps" },
                { "key": "action:restart", "kind": "action", "name": "restart",
                  "says": "Restarts a service.", "effect": "change", "policy": "ask" },
                { "key": "event:kuma/monitor.down", "kind": "event", "name": "kuma",
                  "event": "monitor.down", "says": "every monitor.down of kuma (kuma)" }
            ],
            "drops": [], "drop_files": [], "not_possible": ["Your NAS."],
            "was": { "purpose": "New", "soul": null }, "config": {}, "base": {},
            "commits": { "bots": "abc" }, "valid_until": "2027-01-08T07:00:00Z"
        })
    }

    #[test]
    fn a_first_proposal_reads_whole_with_its_times_in_words_and_every_right() {
        let view = SelfView::read(&herald()).unwrap();
        assert!(view.new);
        assert_eq!(view.soul, Some(Text::New("# Herald\n\nI tell the news.\n".into())));
        let when: Vec<&str> = view.wakes.iter().map(|wake| wake.when.as_str()).collect();
        assert_eq!(
            when,
            ["weekdays at 07:00 (Europe/Amsterdam) — about 22 times a month",
             "at monitor.down of kuma"]
        );
        assert!(!view.wakes[0].needs_right && view.wakes[1].needs_right);
        let rights: Vec<(&str, &str)> =
            view.rights.iter().map(|right| (right.title.as_str(), right.says.as_str())).collect();
        assert_eq!(
            rights,
            [("read: docker-ps", "ssh {host} docker ps"),
             ("action: restart", "Restarts a service. It asks you first, each time."),
             ("be woken", "every monitor.down of kuma (kuma)")]
        );
        let shown = ProposalView::read(&herald()).unwrap();
        assert!(shown.approvable() && !shown.command_shown() && !shown.editable());
        assert_eq!(shown.itself.as_deref(), Some(&view));
    }

    #[test]
    fn what_it_does_not_know_or_cannot_show_is_not_approved() {
        let refused = |change: &dyn Fn(&mut Value)| {
            let mut data = herald();
            change(&mut data);
            let shown = ProposalView::read(&data).unwrap();
            assert!(shown.unreadable && !shown.approvable(), "{data}");
        };
        refused(&|data| data["backend"] = json!("claude-api"));
        refused(&|data| data["argv"] = json!(["rm", "-r", "/"]));
        refused(&|data| data["rights"][0]["says"] = json!(""));
        refused(&|data| data["rights"][0]["kind"] = json!("root"));
        refused(&|data| data["rights"][1]["policy"] = json!("sometimes"));
        refused(&|data| data["rights"][1]["key"] = json!("read:docker-ps"));
        refused(&|data| data["rights"][1]["as"] = json!("root"));
        refused(&|data| data["rights"][1]["rules"] = json!([{ "policy": "auto" }]));
        refused(&|data| {
            data["rights"][1]["rules"] = json!([{ "when": {}, "policy": "auto", "on": "web-1" }])
        });
        refused(&|data| data["rights"] = json!([]));
        refused(&|data| data["watches"][0]["watch"]["schedule"] = json!(null));
        refused(&|data| data["watches"][0]["watch"]["as"] = json!("root"));
        refused(&|data| data["soul"] = json!(["x"]));
        refused(&|data| data["not_possible"] = json!([1]));
    }

    #[test]
    fn an_action_says_when_it_does_not_ask() {
        let says = |policy: &str, rules: Value| {
            policy_text(&json!({ "policy": policy, "rules": rules })).unwrap()
        };
        assert_eq!(says("ask", json!([])), "It asks you first, each time");
        assert_eq!(says("auto", json!([])), "It runs without asking you");
        let rules = json!([{ "when": { "container": ["api"] }, "policy": "auto" },
                           { "when": { "container": ["kuma", "db"], "host": ["web-1"] },
                             "policy": "never" }]);
        assert_eq!(
            says("ask", rules),
            "With container api it runs without asking you; with container kuma or db and host \
             web-1 it never runs; otherwise it asks you first"
        );
    }

    #[test]
    fn a_change_shows_the_lines_that_change_and_what_stays_as_a_count() {
        let mut data = herald();
        let old = "# Herald\n\nOne.\nTwo.\nThree.\nFour.\nFive.\n";
        data["new"] = json!(false);
        data["soul"] = json!(old.replace("Four.", "Vier."));
        data["was"] = json!({ "purpose": "It told.", "soul": old,
                              "skills": { "write": "# When it is morning\n" } });
        let was = data["watches"][0]["watch"].clone();
        data["watches"][0]["was"] = was;
        data["watches"][0]["watch"]["schedule"]["cron"] = json!("30 7 * * *");
        let on = data["watches"][1]["watch"].clone();
        data["watches"][1] = json!({ "watch": on, "was": on });
        let view = SelfView::read(&data).unwrap();
        let line = |text: &str| text.to_string();
        assert_eq!(
            view.soul,
            Some(Text::Changed(vec![
                Change::Gap,
                Change::Same(line("Three.")),
                Change::Removed(line("Four.")),
                Change::Added(line("Vier.")),
                Change::Same(line("Five.")),
            ]))
        );
        assert_eq!(view.skills[0].text, Text::Changed(vec![Change::Gap]));
        assert_eq!((view.wakes.len(), view.wakes_stay), (1, 1));
        assert_eq!(view.wakes[0].was.as_deref(), Some("weekdays at 07:00 (Europe/Amsterdam)"));
        assert_eq!(view.wakes[0].prompt_was, None, "it is told the same");
        assert_eq!(view.purpose_was.as_deref(), Some("It told."));
        data["watches"][0]["watch"]["schedule"]["cron"] = json!("0 7 * * 1-5");
        data["watches"][0]["watch"]["prompt"] = json!("Tell it twice.");
        let view = SelfView::read(&data).unwrap();
        let wake = &view.wakes[0];
        assert_eq!((wake.was.as_deref(), wake.prompt_was.as_deref()), (None, Some("Tell it.")));
    }

    #[test]
    fn a_cron_reads_in_words_when_they_say_all_of_it() {
        for (cron, words) in [
            ("0 7 * * *", "every day at 07:00"),
            ("5 8,20 * * 0,6", "weekends at 08:05 and 20:05"),
            ("0 9 * * 1", "every Monday at 09:00"),
            ("0 9 * * 1,3,5", "every Monday, Wednesday and Friday at 09:00"),
            ("15 * * * 1-5", "weekdays, every hour at 15 past"),
            ("0 7 1 * *", "by the cron 0 7 1 * *"),
            ("0 8-17 * * *", "by the cron 0 8-17 * * *"),
            ("*/30 7 * * *", "by the cron */30 7 * * *"),
            ("0 7 * * 1-3", "by the cron 0 7 * * 1-3"),
        ] {
            assert_eq!(cron_text(cron), words);
        }
    }

    #[test]
    fn it_says_what_choosing_it_gives() {
        let (shown, now) = (ProposalView::read(&herald()).unwrap(), 1_798_000_000.0);
        let view = shown.itself.clone().unwrap();
        let said = |ticked| standing(&shown, &view, ticked, now);
        assert!(said(0).starts_with("Nothing is ticked: it can reach nothing. Choosing A"));
        assert!(said(2).starts_with("It gets 2 of the 3 rights it asks for."));
        let mut data = herald();
        data["status"] = json!("applying");
        let applying = ProposalView::read(&data).unwrap();
        assert!(!applying.approvable());
        assert_eq!(standing(&applying, &view, 0, now), "The host is making it now.");
    }
}
