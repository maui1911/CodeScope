//! Who a bot proposes to be (`docs/bots/new-bot.md` §3): its soul, when it wakes, its skills and
//! the rights it asks for, each with a tick of its own. It is the `~self` proposal on an ask;
//! this reads it, compares it with what the bot is now, and draws it.

use std::collections::BTreeSet;
use std::sync::Arc;

use codescope_bots_proto::hides;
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
/// The most a proposal may hold to be drawn whole, and the longest hash. What a host takes from a
/// bot stays far below these.
const BYTES_MAX: usize = 400_000;
const ROWS_MAX: usize = 5_000;
const HASH_MAX: usize = 100;
/// Past this many pairs of lines, between what two texts begin and end with alike, they are not
/// compared: all of the old one goes and all of the new one comes.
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
        known(data, &KEYS)?;
        if !shows(data) || data["effect"] != "change" {
            return None;
        }
        // It runs nothing: a command beside it would go unseen.
        let empty = |key: &str| match &data[key] {
            Value::Null => true,
            Value::Array(list) => list.is_empty(),
            Value::Object(fields) => fields.is_empty(),
            _ => false,
        };
        if !empty("argv") || !empty("input") || data["hash"].as_str()?.len() > HASH_MAX {
            return None;
        }
        let (new, before) = (data["new"].as_bool()?, &data["was"]);
        known(before, &["purpose", "soul", "skills"])?;
        let rights = each(&data["rights"])?.iter().map(right).collect::<Option<Vec<_>>>()?;
        let keys: BTreeSet<&str> = rights.iter().map(|right| right.key.as_str()).collect();
        if keys.len() != rights.len() {
            return None;
        }
        let (mut wakes, mut wakes_stay) = (Vec::new(), 0);
        for one in each(&data["watches"])? {
            known(one, &["watch", "was", "right", "a_month"])?;
            if one["watch"] == one["was"] && one["right"].is_null() {
                one["watch"].as_object()?;
                wakes_stay += 1;
            } else {
                wakes.push(wake(one, &keys)?);
            }
        }
        let skills = each(&data["skills"])?.iter().map(|skill| {
            known(skill, &["name", "for", "text"])?;
            let name = skill["name"].as_str()?.to_string();
            let was = optional(&before["skills"][&name])?;
            Some(SkillView { text: compared(was.as_deref(), skill["text"].as_str()?), name })
        });
        let (purpose, soul) = (optional(&data["purpose"])?, optional(&data["soul"])?);
        let soul_was = optional(&before["soul"])?;
        // A first one gives both whole, and a change of the soul says what it was.
        let whole = if new {
            purpose.is_some() && soul.is_some() && soul_was.is_none()
        } else {
            soul.is_none() || soul_was.is_some()
        };
        if !whole {
            return None;
        }
        Some(SelfView {
            name: data["name"].as_str()?.to_string(),
            new,
            purpose,
            purpose_was: optional(&before["purpose"])?,
            soul: soul.map(|soul| compared(soul_was.as_deref(), &soul)),
            wakes,
            wakes_stay,
            skills: skills.collect::<Option<Vec<_>>>()?,
            rights,
            drops: lines(&data["drops"])?,
            not_possible: lines(&data["not_possible"])?,
        })
    }
}

/// `value` as an object that holds only `keys`.
fn known<'a>(value: &'a Value, keys: &[&str]) -> Option<&'a serde_json::Map<String, Value>> {
    value.as_object().filter(|fields| fields.keys().all(|key| keys.contains(&key.as_str())))
}

/// Whether the card can draw all of `data` as it is: not more than it can hold, and, but for what
/// the bot has already, no character that hides or turns text.
fn shows(data: &Value) -> bool {
    fn sum(value: &Value, has_already: bool, bytes: &mut usize, rows: &mut usize) -> bool {
        match value {
            Value::String(text) => {
                *bytes += text.len();
                *rows += text.matches('\n').count();
                has_already || !text.chars().any(hides)
            }
            Value::Array(list) => {
                *rows += list.len();
                list.iter().all(|one| sum(one, has_already, bytes, rows))
            }
            Value::Object(fields) => fields.iter().all(|(key, one)| {
                let unseen = key == "config" || key == "base" || key == "drop_files";
                let stays = key == "watch" && fields.get("was") == Some(one);
                unseen || sum(one, has_already || key == "was" || stays, bytes, rows)
            }),
            _ => true,
        }
    }
    let (mut bytes, mut rows) = (0, 0);
    sum(data, false, &mut bytes, &mut rows) && bytes <= BYTES_MAX && rows <= ROWS_MAX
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
    let text = |key: &str| data[key].as_str().filter(|text| !text.is_empty());
    let (key, kind, name) = (text("key")?, text("kind")?, text("name")?);
    let says = text("says")?;
    let mut keys = vec!["key", "kind", "name", "says"];
    let mut named = format!("{kind}:{name}");
    let (title, says) = match kind {
        "read" => (format!("read: {name}"), says.to_string()),
        "server" => (format!("server: {name}"), says.to_string()),
        "web" => (format!("web address: {name}"), says.to_string()),
        "bot" => (format!("bot: {name}"), says.to_string()),
        "code" => (format!("code: {name}"), says.to_string()),
        "event" => {
            keys.push("event");
            let event = optional(&data["event"])?;
            if let Some(event) = &event {
                named.push_str(&format!("/{event}"));
            }
            let joins = key.starts_with("open-case-");
            if joins {
                named.insert_str(0, "open-case-");
            }
            let does = if joins {
                "It goes on a case that is open already, and opens none."
            } else {
                "It opens a case, or goes on the one that is open."
            };
            (format!("be woken {}", event_text(name, event.as_deref())), does.to_string())
        }
        "action" => {
            keys.extend(["effect", "policy", "rules"]);
            let effect = text("effect")?;
            if !["read", "change", "outward", "irreversible"].contains(&effect) {
                return None;
            }
            let says = says.trim_end_matches('.');
            (format!("action: {name} ({effect})"), format!("{says}. {}.", policy_text(data)?))
        }
        _ => return None,
    };
    known(data, &keys)?;
    (key == named).then(|| RightView { key: key.to_string(), title, says })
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
        known(rule, &["when", "policy"])?;
        let when = rule["when"].as_object()?.iter().map(|(input, values)| {
            Some(format!("{input} {}", lines(values)?.join(" or ")))
        });
        let when = when.collect::<Option<Vec<_>>>()?.join(" and ");
        said.push(format!("with {when} {}", does(&rule["policy"])?));
    }
    Some(format!("{}; otherwise {default}", said.join("; ").replacen("with", "With", 1)))
}

/// `at "monitor.down" of kuma`. The kind of a webhook's event is free text, so it is quoted.
fn event_text(connector: &str, event: Option<&str>) -> String {
    match event {
        Some(event) => format!("at {event:?} of {connector}"),
        None => format!("at every event of {connector}"),
    }
}

/// A watch that comes or changes; `None` when its right is not among `rights`.
fn wake(one: &Value, rights: &BTreeSet<&str>) -> Option<WakeView> {
    let (watch, was) = (&one["watch"], &one["was"]);
    let needs_right = match &one["right"] {
        Value::Null => false,
        Value::String(right) if rights.contains(right.as_str()) => true,
        _ => return None,
    };
    // Only the owner sets these: a bot's change keeps or loses one, and never gives it.
    let given = |now: &Value, was: &Value| !now.is_null() && now != was;
    if given(&watch["precheck"], &was["precheck"])
        || given(&watch["reopen_within"], &was["reopen_within"])
        || given(&watch["schedule"]["grace"], &was["schedule"]["grace"])
    {
        return None;
    }
    let a_month = match (&one["a_month"], watch["schedule"].is_null()) {
        (Value::Null, true) => None,
        (times, false) => Some(times.as_u64()?),
        _ => return None,
    };
    let now = when(watch, None)?;
    let before = if was.is_null() { None } else { Some(when(was, None)?) };
    let prompt = watch["prompt"].as_str()?.to_string();
    Some(WakeView {
        when: when(watch, a_month)?,
        was: before.filter(|before| *before != now),
        prompt_was: optional(&was["prompt"])?.filter(|before| *before != prompt),
        prompt,
        needs_right,
    })
}

/// When `watch` wakes its bot, in words, with all that its owner set on it; `None` for one that
/// CodeScope cannot read.
fn when(watch: &Value, a_month: Option<u64>) -> Option<String> {
    known(watch, &WATCH_KEYS)?;
    let mut said = match (&watch["schedule"], &watch["on"]) {
        (schedule @ Value::Object(_), Value::Null) => {
            known(schedule, &["cron", "tz", "grace"])?;
            let cron = cron_text(schedule["cron"].as_str()?);
            format!("{cron} ({})", schedule["tz"].as_str()?)
        }
        (Value::Null, on @ Value::Object(_)) => {
            known(on, &["connector", "kind"])?;
            event_text(on["connector"].as_str()?, optional(&on["kind"])?.as_deref())
        }
        _ => return None,
    };
    match optional(&watch["case"])?.as_deref() {
        None | Some("open") => {}
        Some("attach") => said.push_str(", on a case that is open already"),
        _ => return None,
    }
    if let Some(times) = a_month {
        let times_word = if times == 1 { "time" } else { "times" };
        said.push_str(&format!(" — about {times} {times_word} a month"));
    }
    match optional(&watch["kind"])?.as_deref() {
        None | Some("incident") if watch["on"].is_null() => said.push_str(" · as an incident"),
        Some("chat") if !watch["on"].is_null() => said.push_str(" · as a chat"),
        None | Some("incident" | "chat") => {}
        Some("support") => said.push_str(" · as a support case"),
        _ => return None,
    }
    match optional(&watch["priority"])?.as_deref() {
        None => {}
        Some(priority @ ("urgent" | "normal" | "background")) => {
            said.push_str(&format!(" · {priority}"));
        }
        _ => return None,
    }
    if let Some(grace) = optional(&watch["schedule"]["grace"])? {
        said.push_str(&format!(" · up to {grace} late"));
    }
    if let Some(within) = optional(&watch["reopen_within"])? {
        said.push_str(&format!(" · reopens its case within {within}"));
    }
    if !watch["precheck"].is_null() {
        said.push_str(" · when its check finds something");
    }
    match &watch["wake"] {
        Value::Null | Value::Bool(true) => {}
        Value::Bool(false) => said.push_str(" · noted on a case, without waking it"),
        _ => return None,
    }
    match &watch["paused"] {
        Value::Null | Value::Bool(false) => {}
        Value::Bool(true) => said.push_str(" · paused"),
        _ => return None,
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
    // Split at each line break, so that one more or less at the end is a line too.
    let (was, now) = match (was.strip_suffix('\n'), now.strip_suffix('\n')) {
        (Some(was), Some(now)) => (was, now),
        _ => (was, now),
    };
    let (old, new): (Vec<&str>, Vec<&str>) = (was.split('\n').collect(), now.split('\n').collect());
    let head = old.iter().zip(&new).take_while(|(old, new)| old == new).count();
    let (old_rest, new_rest) = (&old[head..], &new[head..]);
    let tail = old_rest.iter().rev().zip(new_rest.iter().rev());
    let tail = tail.take_while(|(old, new)| old == new).count();
    let (old_mid, new_mid) =
        (&old_rest[..old_rest.len() - tail], &new_rest[..new_rest.len() - tail]);
    let same = |lines: &[&str]| {
        lines.iter().map(|line| Change::Same(line.to_string())).collect::<Vec<_>>()
    };
    let mut all = same(&old[..head]);
    differing(old_mid, new_mid, &mut all);
    all.extend(same(&old_rest[old_rest.len() - tail..]));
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

/// Adds what becomes of `old` in `new`, line by line, to `all`.
fn differing(old: &[&str], new: &[&str], all: &mut Vec<Change>) {
    if old.len().saturating_mul(new.len()) > COMPARED_MAX {
        all.extend(old.iter().map(|line| Change::Removed(line.to_string())));
        all.extend(new.iter().map(|line| Change::Added(line.to_string())));
        return;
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
    let (mut i, mut j) = (0, 0);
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
                    .child(words(purpose, ink, theme))
                    .children(was.map(|_| quiet_line("It was:", dim)))
                    .children(was.map(|was| words(was, dim, theme))),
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
                    .child(words(&wake.prompt, ink, theme))
                    .children(wake.prompt_was.as_ref().map(|_| quiet_line("It was told:", dim)))
                    .children(wake.prompt_was.as_ref().map(|was| words(was, dim, theme)));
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
                            this.tick(follow, &ask, &hash, &key, cx);
                        }),
                    )
                }));
            }
            block = block.child(rights);
        }
        if !view.not_possible.is_empty() {
            let lines = view.not_possible.join("\n");
            block = block.child(part("NOT POSSIBLE YET").child(words(&lines, ink, theme)));
        }
        let said = standing(proposal, view, live.ticked(ask, &proposal.hash).len(), now_secs());
        let divider = theme::divider(theme);
        let said = quiet_line(said, dim).pt(px(8.0)).border_t_1().border_color(divider);
        block.child(said).into_any_element()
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
                // What it had connected in the chat it has already.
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

/// The box of a tick.
pub(crate) fn tick_box(on: bool, theme: &Arc<Theme>) -> gpui::Div {
    let accent = theme::accent(theme);
    div()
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
        .children(on.then_some("✓"))
}

fn right_row(
    id: String,
    right: &RightView,
    on: bool,
    theme: &Arc<Theme>,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(SharedString::from(id))
        .flex()
        .flex_row()
        .items_start()
        .gap(px(8.0))
        .px(px(6.0))
        .py(px(4.0))
        .rounded(px(4.0))
        .child(tick_box(on, theme))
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

/// What the bot wrote, in a box: outside one, the card itself speaks, so a bot can't write a line
/// that looks like the card's.
fn words(text: &str, color: gpui::Hsla, theme: &Arc<Theme>) -> gpui::Div {
    div()
        .flex()
        .flex_col()
        .p(px(8.0))
        .rounded(px(4.0))
        .bg(theme::canvas(theme))
        .text_size(px(12.5))
        .text_color(color)
        .when(!text.is_empty(), |s| s.child(SharedString::from(text.trim_end().to_string())))
}

/// A text whole, or line by line where it changes, as it is written: rendered as Markdown it
/// could hide some of what is approved.
fn text_box(text: &Text, theme: &Arc<Theme>) -> gpui::Div {
    let frame = words("", theme::ink(theme), theme);
    match text {
        Text::New(text) => words(text, theme::ink(theme), theme),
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
                  "event": "monitor.down", "says": "every monitor.down of kuma (kuma)" },
                { "key": "bot:sentinel", "kind": "bot", "name": "sentinel",
                  "says": "ask Sentinel things" },
                { "key": "code:git/acme/portal", "kind": "code", "name": "git/acme/portal",
                  "says": "read all its source code" }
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
             "at \"monitor.down\" of kuma"]
        );
        assert!(!view.wakes[0].needs_right && view.wakes[1].needs_right);
        let rights: Vec<(&str, &str)> =
            view.rights.iter().map(|right| (right.title.as_str(), right.says.as_str())).collect();
        assert_eq!(
            rights,
            [("read: docker-ps", "ssh {host} docker ps"),
             ("action: restart (change)", "Restarts a service. It asks you first, each time."),
             ("be woken at \"monitor.down\" of kuma",
              "It opens a case, or goes on the one that is open."),
             ("bot: sentinel", "ask Sentinel things"),
             ("code: git/acme/portal", "read all its source code")]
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
        refused(&|data| data["rights"][1] = data["rights"][0].clone());
        refused(&|data| data["watches"][0]["watch"]["schedule"] = json!(null));
        refused(&|data| data["watches"][0]["watch"]["as"] = json!("root"));
        refused(&|data| data["soul"] = json!(["x"]));
        refused(&|data| data["not_possible"] = json!([1]));
        // Inside its parts too.
        refused(&|data| data["skills"][0]["run_as"] = json!("root"));
        refused(&|data| data["watches"][0]["repeat"] = json!(true));
        refused(&|data| data["watches"][0]["watch"]["schedule"]["except"] = json!(["Monday"]));
        refused(&|data| data["watches"][1]["watch"]["on"]["from"] = json!("anyone"));
        refused(&|data| data["watches"][0] = json!({}));
        refused(&|data| data["was"]["config"] = json!({}));
        // A value it does not know, or one that only the owner gives.
        refused(&|data| data["effect"] = json!("irreversible"));
        refused(&|data| data["rights"][1]["effect"] = json!("magic"));
        refused(&|data| data["rights"][0]["policy"] = json!("auto"));
        refused(&|data| data["rights"][0]["key"] = json!("read:docker-logs"));
        refused(&|data| data["rights"][2]["event"] = json!(null));
        refused(&|data| data["watches"][1]["watch"]["case"] = json!("each"));
        refused(&|data| data["watches"][0]["watch"]["kind"] = json!("host"));
        refused(&|data| data["watches"][0]["watch"]["priority"] = json!("first"));
        refused(&|data| data["watches"][0]["watch"]["precheck"] = json!({ "kind": "http" }));
        refused(&|data| data["watches"][0]["watch"]["schedule"]["grace"] = json!("90d"));
        refused(&|data| data["watches"][1]["watch"]["reopen_within"] = json!("90d"));
        // A first one is whole, and says how often it wakes.
        refused(&|data| data["soul"] = json!(null));
        refused(&|data| data["purpose"] = json!(null));
        refused(&|data| data["was"]["soul"] = data["soul"].clone());
        refused(&|data| data["watches"][0]["a_month"] = json!(null));
        refused(&|data| data["watches"][1]["a_month"] = json!(3));
        // What hides or turns text, and more than can be drawn.
        refused(&|data| data["skills"][0]["name"] = json!("write\u{200b}"));
        refused(&|data| data["watches"][0]["watch"]["prompt"] = json!("a\u{202e}b"));
        refused(&|data| data["soul"] = json!("a\rb"));
        refused(&|data| data["soul"] = json!("x".repeat(BYTES_MAX)));
        refused(&|data| data["soul"] = json!("\n".repeat(ROWS_MAX)));
        refused(&|data| data["hash"] = json!("a".repeat(HASH_MAX + 1)));
    }

    #[test]
    fn two_events_never_read_as_one() {
        let of = |key: &str, event: Value| {
            let says = "every event of jobs (webhook)";
            let data = json!({ "key": key, "kind": "event", "name": "jobs", "event": event,
                               "says": says });
            right(&data).unwrap()
        };
        let all = of("event:jobs", json!(null));
        assert_eq!(all.title, "be woken at every event of jobs");
        let one = of("event:jobs/event", json!("event"));
        assert_eq!(one.title, "be woken at \"event\" of jobs");
        let odd = of("event:jobs/a\" of jobs", json!("a\" of jobs"));
        assert_eq!(odd.title, "be woken at \"a\\\" of jobs\" of jobs", "it can't end the quote");
        let joins = of("open-case-event:jobs", json!(null));
        assert!(joins.title == all.title && joins.says.contains("opens none"));
    }

    #[test]
    fn what_its_owner_set_on_a_watch_is_said_and_may_stay() {
        let mut data = herald();
        let was = json!({ "id": "look", "kind": "incident", "prompt": "Look.", "wake": true,
            "schedule": { "cron": "0 2 * * *", "tz": "UTC", "grace": "2h" },
            "precheck": { "kind": "http" }, "priority": "background", "reopen_within": "3d" });
        let mut watch = was.clone();
        watch["schedule"]["cron"] = json!("0 3 * * *");
        data["watches"] = json!([{ "watch": watch, "was": was, "a_month": 30 }]);
        data["rights"] = json!([]);
        let view = SelfView::read(&data).unwrap();
        let set = " · as an incident · background · up to 2h late · reopens its case within 3d · \
                   when its check finds something";
        let now = format!("every day at 03:00 (UTC) — about 30 times a month{set}");
        assert_eq!(view.wakes[0].when, now);
        assert_eq!(view.wakes[0].was, Some(format!("every day at 02:00 (UTC){set}")));
    }

    #[test]
    fn a_comparison_leaves_out_no_change() {
        let line = |text: &str| text.to_string();
        let end = vec![Change::Same(line("Hello")), Change::Added(line(""))];
        assert_eq!(compared(Some("Hello"), "Hello\n"), Text::Changed(end));
        let long: String = (0..2_001).map(|n| format!("old {n}\n")).collect();
        let short: String = (0..200).map(|n| format!("new {n}\n")).collect();
        let Text::Changed(all) = compared(Some(&format!("Top\n{long}")), &format!("Top\n{short}"))
        else {
            panic!("it has both")
        };
        let count = |is: fn(&Change) -> bool| all.iter().filter(|line| is(line)).count();
        assert_eq!(count(|line| matches!(line, Change::Removed(_))), 2_001);
        assert_eq!(count(|line| matches!(line, Change::Added(_))), 200);
        assert_eq!(all[0], Change::Same(line("Top")));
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
        let mut blank = data.clone();
        blank["was"]["soul"] = json!(null);
        assert_eq!(SelfView::read(&blank), None, "what its soul was is not there");
        // One that another watch kept from its events comes with a right, though it stays the same.
        let mut freed = data.clone();
        freed["watches"][1]["right"] = json!("event:kuma/monitor.down");
        let freed = SelfView::read(&freed).unwrap();
        assert!(freed.wakes_stay == 0 && freed.wakes[1].needs_right);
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
        assert!(said(0).starts_with("Nothing is ticked: it gets no new right. Choosing A"));
        assert!(said(2).starts_with("It gets 2 of the 5 rights it asks for."));
        let mut data = herald();
        data["status"] = json!("applying");
        let applying = ProposalView::read(&data).unwrap();
        assert!(!applying.approvable());
        assert_eq!(standing(&applying, &view, 0, now), "The host is making it now.");
    }
}
