//! A bot's page (`docs/bots/README.md` §6): its Chat, your home conversation with it, and its
//! Cases, each with its timeline. It takes the work-area slot, like the Control room, and
//! reads everything from the host: the bot's cases, then the case on show with its timeline.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};

use codescope_bots_proto::api::{BotView, CaseDetail, CaseView, MESSAGE_MAX, TimelineEntry};
use codescope_bots_proto::{AskOption, CaseKind, CaseStatus};
use codescope_core::bot_hosts::{self, CaseMove, HostError};
use gpui::{AppContext as _, Context, FocusHandle, ScrollHandle, Window};
use serde_json::Value;

use crate::app::{AppShell, ToastKind};
use crate::bots::clip;
use crate::dialogs::confirm::ConfirmSpec;
use crate::text_area::TextArea;

const VERSION: &str = env!("CARGO_PKG_VERSION");

const TEXT_MAX: usize = 4_000;
const TITLE_MAX: usize = 200;
const QUESTION_MAX: usize = 600;
const LABEL_MAX: usize = 60;
const DETAIL_MAX: usize = 200;
const NOTE_MAX: usize = 300;
/// The lines of a read's output an evidence card shows.
const OUTPUT_LINES: usize = 40;
/// The newest lines of a timeline drawn; a long-lived case draws its last ones, not every one
/// on every frame.
const DRAWN_MAX: usize = 1_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BotTab {
    Chat,
    Cases,
    Memory,
}

/// Which conversation the Chat tab shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ChatOn {
    /// The bot's newest chat case, or a new one when it has none.
    Newest,
    /// A new conversation: the next message starts one.
    New,
    /// The case a message just landed on, or that another bot moved here, until a read of the
    /// cases has it as the newest chat; the Chat tab then follows the newest one again.
    Case(String),
}

/// Where the composer's message goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Destination {
    /// On this case.
    Case(String),
    /// It opens a new chat case.
    NewChat,
}

/// A message on its way, kept with its id until the host took it, so sending it again to the
/// same place after a failure changes nothing on the host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Sending {
    pub client_id: String,
    pub text: String,
    pub to: Destination,
    pub done: bool,
}

/// Tells each opened page from those before it, so a request's answer only lands on its own.
static NEXT_PAGE: AtomicU64 = AtomicU64::new(1);

pub(crate) struct BotPage {
    /// This page's own number; an answer to a request of a page since closed carries another.
    pub generation: u64,
    /// This device's id on the host, which names the host across follows.
    pub device: String,
    pub bot: String,
    pub tab: BotTab,
    pub chat: ChatOn,
    /// The case the Cases tab shows.
    pub selected: Option<String>,
    /// The bot's cases, newest first; `None` until read.
    pub cases: Option<Vec<CaseView>>,
    /// The case on show, with its timeline, while it is the one asked for.
    pub detail: Option<CaseDetail>,
    /// Why the last read failed.
    pub error: Option<String>,
    pub composer: TextArea,
    pub focus: FocusHandle,
    /// The timeline's; it goes to the bottom when the timeline shown grows or changes.
    pub scroll: ScrollHandle,
    pub sending: Option<Sending>,
    pub send_error: Option<String>,
    /// A resolve or reopen is on its way.
    pub moving: bool,
    /// The bot is being taken off its host.
    pub removing: bool,
    /// The Memory tab.
    pub memory: crate::bot_memory::MemoryPage,
    /// Earlier entries of the timeline on show are on their way.
    pub reading_earlier: bool,
    /// The owner read earlier pages: the timeline draws from its oldest and stays where it is
    /// when an entry comes in.
    pub reading_back: bool,
    reading: bool,
    read_again: bool,
}

impl BotPage {
    /// Where a message written now goes; `None` until that is known, which on the Chat tab
    /// takes a read of the cases.
    pub fn destination(&self) -> Option<Destination> {
        destination(self.tab, &self.chat, self.selected.as_deref(), self.cases.as_deref())
    }

    /// On the Cases tab with none picked, pick the first of the list; whether it did.
    fn pick_first_case(&mut self) -> bool {
        if self.tab != BotTab::Cases || self.selected.is_some() {
            return false;
        }
        let first = self.cases.as_deref().and_then(|cases| case_order(cases).first().copied());
        self.selected = first.map(|case| case.id.clone());
        self.selected.is_some()
    }

    /// The case the open tab shows; `None` for a new conversation or before the cases are read.
    pub fn shown(&self) -> Option<String> {
        shown_case(self.tab, &self.chat, self.selected.as_deref(), self.cases.as_deref())
    }

    /// The timeline of the case on show, when it is read and still the one on show.
    pub fn shown_detail(&self) -> Option<&CaseDetail> {
        let shown = self.shown()?;
        self.detail.as_ref().filter(|detail| detail.case.id == shown)
    }
}

fn shown_case(
    tab: BotTab,
    chat: &ChatOn,
    selected: Option<&str>,
    cases: Option<&[CaseView]>,
) -> Option<String> {
    match (tab, chat) {
        (BotTab::Memory, _) => None,
        (BotTab::Cases, _) => selected.map(str::to_string),
        (BotTab::Chat, ChatOn::New) => None,
        (BotTab::Chat, ChatOn::Case(case)) => Some(case.clone()),
        (BotTab::Chat, ChatOn::Newest) => newest_chat(cases?).map(|case| case.id.clone()),
    }
}

/// The case on show, when `cases` no longer has it: it moved to another bot, or there are too many
/// newer ones.
fn no_longer_listed(on_show: Option<String>, cases: &[CaseView]) -> Option<String> {
    on_show.filter(|on_show| !cases.iter().any(|case| &case.id == on_show))
}

/// Whether `case`, as just read for `bot`'s page, is another bot's now and still the one `on_show`.
fn moved_on_show(case: &CaseView, bot: &str, on_show: Option<&str>) -> bool {
    case.bot != bot && on_show == Some(case.id.as_str())
}

fn destination(
    tab: BotTab,
    chat: &ChatOn,
    selected: Option<&str>,
    cases: Option<&[CaseView]>,
) -> Option<Destination> {
    match (tab, chat) {
        (BotTab::Memory, _) => None,
        (BotTab::Cases, _) => selected.map(|case| Destination::Case(case.to_string())),
        (BotTab::Chat, ChatOn::New) => Some(Destination::NewChat),
        (BotTab::Chat, ChatOn::Case(case)) => Some(Destination::Case(case.clone())),
        (BotTab::Chat, ChatOn::Newest) => Some(match newest_chat(cases?) {
            Some(case) => Destination::Case(case.id.clone()),
            None => Destination::NewChat,
        }),
    }
}

/// After a message sent from `from` (the tab, the Chat tab's conversation and the Cases tab's
/// pick then) landed on `case`, the conversation it was written in follows it there; one the
/// owner left since stays where the owner put it.
fn land(
    from: &(BotTab, ChatOn, Option<String>),
    case: String,
    chat: &mut ChatOn,
    selected: &mut Option<String>,
) {
    match from {
        (BotTab::Chat, was, _) if chat == was => *chat = ChatOn::Case(case),
        (BotTab::Cases, _, was) if selected == was => *selected = Some(case),
        _ => {}
    }
}

/// Once the case a message landed on, or that moved here, is the newest chat of `cases`, the Chat
/// tab follows the newest one again.
fn follow_newest(chat: &mut ChatOn, cases: &[CaseView]) {
    if let ChatOn::Case(landed) = chat
        && newest_chat(cases).is_some_and(|case| &case.id == landed)
    {
        *chat = ChatOn::Newest;
    }
}

/// The bot's newest conversation; a chat case the host opened for work of its own is none.
pub(crate) fn newest_chat(cases: &[CaseView]) -> Option<&CaseView> {
    let chats = cases.iter().filter(|case| case.kind == CaseKind::Chat && !case.background);
    chats.max_by(|a, b| a.opened_at.cmp(&b.opened_at))
}

/// The Cases tab's order: needs you, then open, then resolved; each the last changed first.
pub(crate) fn case_order(cases: &[CaseView]) -> Vec<&CaseView> {
    let rank = |case: &CaseView| match case.status {
        CaseStatus::NeedsYou => 0,
        CaseStatus::Open => 1,
        _ => 2,
    };
    let mut ordered: Vec<&CaseView> = cases.iter().collect();
    ordered.sort_by(|a, b| rank(a).cmp(&rank(b)).then_with(|| b.updated_at.cmp(&a.updated_at)));
    ordered
}

fn clip_case(case: &mut CaseView) {
    case.title = clip(&case.title, TITLE_MAX);
    case.summary = clip(&case.summary, 400);
}

/// Who wrote a line of a conversation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Who {
    /// The owner, from this device.
    You,
    /// The owner, from another device or channel: its name.
    YouOn(String),
    /// The bot, by its id.
    Bot(String),
}

/// How a note reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Tone {
    Quiet,
    Good,
    Bad,
}

/// One entry of a timeline, ready to draw: its text clipped, its ids resolved.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Line {
    Said { who: Who, text: String },
    Event { source: String, title: String, body: String, outside: bool },
    Ask {
        id: String,
        asker: String,
        question: String,
        options: Vec<AskOption>,
        /// When it expires, and the option that counts then.
        expires: Option<(String, String)>,
    },
    /// What a read returned, as the host recorded it.
    Evidence { read: String, command: String, output: String, cut: bool, failed: bool },
    /// How a run of an action ended: `r_3 · docker.restart on web-1`, its command, its output,
    /// and for an end that is not plain `done` what that means.
    Run {
        title: String,
        command: String,
        output: String,
        cut: bool,
        /// `DONE`, `FAILED`, `STALE` or `UNKNOWN`.
        chip: &'static str,
        tone: Tone,
        why: Option<String>,
    },
    Note { text: String, tone: Tone },
}

/// A timeline entry with when it happened.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Entry {
    pub at: String,
    pub line: Line,
}

fn text<'a>(data: &'a Value, key: &str) -> &'a str {
    data.get(key).and_then(Value::as_str).unwrap_or_default()
}

/// How `by` (`codescope:d_1`, a bot's id, `router`) reads, `you` for this device.
fn by_whom(by: &str, device: &str, bot_name: &dyn Fn(&str) -> String) -> String {
    match by.strip_prefix("codescope:") {
        Some(id) if id == device => "you".to_string(),
        Some(_) => "you on another device".to_string(),
        None if by.starts_with("phone:") => "you on your phone".to_string(),
        None if by == "router" => "a new event".to_string(),
        None => clip(&bot_name(by), LABEL_MAX),
    }
}

fn capital(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map(|first| first.to_uppercase().chain(chars).collect()).unwrap_or_default()
}

/// The answer `key` of entry `data`, with the label the host wrote beside it, or the ask's own
/// for an entry of an older host.
fn option_line(data: &Value, options: Option<&Vec<AskOption>>, key: &str) -> String {
    let asked = options.and_then(|options| options.iter().find(|o| o.key == key));
    let label = match text(data, "label") {
        "" => asked.map(|option| option.label.clone()),
        label => Some(clip(label, LABEL_MAX)),
    };
    match label {
        Some(label) => format!("{key} · {label}"),
        None => key.to_string(),
    }
}

/// The timeline just read, joined to the one on show: the earlier entries already read stay when
/// the new read reaches back to them, so a page read on request isn't lost at the next read.
pub(crate) fn joined(shown: Option<&CaseDetail>, mut read: CaseDetail) -> CaseDetail {
    let Some(shown) = shown.filter(|shown| shown.case.id == read.case.id) else {
        return read;
    };
    let (Some(first), Some(last)) = (read.timeline.first(), shown.timeline.last()) else {
        return read;
    };
    // A whole timeline needs nothing; past a gap, the earlier entries can't be joined.
    if read.older.is_none() || first.id > last.id {
        return read;
    }
    let first = first.id;
    let earlier: Vec<TimelineEntry> =
        shown.timeline.iter().take_while(|entry| entry.id < first).cloned().collect();
    if !earlier.is_empty() {
        read.older = shown.older;
        read.timeline.splice(0..0, earlier);
    }
    read
}

/// Puts `page`, read on request before entry `before`, in front of the timeline on show; whether
/// it still fit there.
pub(crate) fn with_earlier(shown: &mut CaseDetail, before: i64, page: CaseDetail) -> bool {
    if shown.case.id != page.case.id || shown.older != Some(before) {
        return false;
    }
    let earlier = page.timeline.into_iter().filter(|entry| entry.id < before);
    shown.timeline.splice(0..0, earlier);
    shown.older = page.older;
    true
}

/// The entries to draw, with how many are left out before and after them: the newest, or the
/// oldest once the owner reads `back` through earlier pages.
pub(crate) fn drawn(entries: &[Entry], back: bool) -> (usize, &[Entry], usize) {
    let hidden = entries.len().saturating_sub(DRAWN_MAX);
    match back {
        true => (0, &entries[..entries.len() - hidden], hidden),
        false => (hidden, &entries[hidden..], 0),
    }
}

/// The lines of a timeline, oldest first. `device` is this CodeScope's id on the host, so its
/// own messages read as *you*; `bot_name` names a bot by its id.
pub(crate) fn lines(
    timeline: &[TimelineEntry],
    device: &str,
    bot_name: &dyn Fn(&str) -> String,
) -> Vec<Entry> {
    let mut options: HashMap<String, Vec<AskOption>> = HashMap::new();
    let mut entries = Vec::new();
    for entry in timeline {
        let data = &entry.data;
        let note = |text: String, tone| Line::Note { text: clip(&text, NOTE_MAX), tone };
        let line = match entry.kind.as_str() {
            "event" => event_line(data, device),
            "message" => Line::Said {
                who: Who::Bot(text(data, "from").to_string()),
                text: clip(text(data, "text"), TEXT_MAX),
            },
            "ask" => {
                let id = text(data, "ask").to_string();
                let mut asked: Vec<AskOption> = data
                    .get("options")
                    .and_then(|options| serde_json::from_value(options.clone()).ok())
                    .unwrap_or_default();
                for option in &mut asked {
                    option.label = clip(&option.label, LABEL_MAX);
                    option.detail = clip(&option.detail, DETAIL_MAX);
                }
                options.insert(id.clone(), asked.clone());
                Line::Ask {
                    id,
                    asker: text(data, "asker").to_string(),
                    question: clip(text(data, "question"), QUESTION_MAX),
                    options: asked,
                    expires: data.get("expires_at").and_then(Value::as_str).map(|expires| {
                        (expires.to_string(), text(data, "on_expiry").to_string())
                    }),
                }
            }
            "answer" => {
                let asked = options.get(text(data, "ask"));
                let who = capital(&by_whom(text(data, "via"), device, bot_name));
                if let Some(option) = data.pointer("/answer/option").and_then(Value::as_str) {
                    let mut said = format!("{who} answered {}", option_line(data, asked, option));
                    if let Some(approved) = data.pointer("/answer/approved").and_then(Value::as_str)
                    {
                        said.push_str(&format!(", which approves {approved}"));
                        said.push_str(&rights_line(&data["answer"]));
                        if let Some(made) = data.pointer("/answer/made/bot") {
                            let made = bot_name(made.as_str().unwrap_or_default());
                            let made = clip(&made, LABEL_MAX);
                            said.push_str(&format!(
                                " and makes {made}: it speaks to you in its own chat, under Bots"
                            ));
                        }
                    }
                    if data.pointer("/answer/outdated").is_some() {
                        said.push_str(
                            "; the bots repo had changed, so nothing did and it looks again",
                        );
                        entries.push(Entry { at: entry.at.clone(), line: note(said, Tone::Quiet) });
                        continue;
                    }
                    note(said, Tone::Good)
                } else if let Some(said) = data.pointer("/answer/text").and_then(Value::as_str) {
                    note(format!("{who} answered: {said}"), Tone::Good)
                } else if let Some(option) = data.pointer("/expired/option").and_then(Value::as_str)
                {
                    let fallback = option_line(data, asked, option);
                    note(format!("No answer in time, so {fallback} counts"), Tone::Quiet)
                } else if data.get("withdrawn_by").is_some() {
                    let by = by_whom(text(data, "withdrawn_by"), device, bot_name);
                    note(format!("The ask was withdrawn by {by}"), Tone::Quiet)
                } else {
                    note("The ask was closed".to_string(), Tone::Quiet)
                }
            }
            "status" => {
                let by = by_whom(text(data, "by"), device, bot_name);
                match text(data, "status") {
                    "resolved" => note(format!("Resolved by {by}"), Tone::Good),
                    "open" => note(format!("Reopened by {by}"), Tone::Quiet),
                    other => note(format!("Now {other}, by {by}"), Tone::Quiet),
                }
            }
            "wake" => {
                let bot = bot_name(text(data, "bot"));
                let retrying = data.get("retrying").and_then(Value::as_bool) == Some(true);
                let again = if retrying { " · trying again" } else { "" };
                match data.get("outcome").and_then(Value::as_str) {
                    None => {
                        let events = data.get("events").and_then(Value::as_u64).unwrap_or(0);
                        let attempt = data.get("attempt").and_then(Value::as_u64).unwrap_or(1);
                        let mut said = format!("{bot} woke");
                        if events > 1 {
                            said.push_str(&format!(" · {events} events"));
                        }
                        if attempt > 1 {
                            said.push_str(&format!(" · attempt {attempt}"));
                        }
                        note(said, Tone::Quiet)
                    }
                    Some("done") => note(format!("{bot} is done"), Tone::Quiet),
                    Some("interrupted") => {
                        note(format!("{bot}'s wake was interrupted{again}"), Tone::Bad)
                    }
                    Some(outcome) if outcome.starts_with("waits: ") => {
                        let why = &outcome["waits: ".len()..];
                        let waits = "it waits for the plan";
                        note(format!("{bot}'s wake stopped at {why} · {waits}"), Tone::Bad)
                    }
                    Some(outcome) => note(format!("{bot}'s wake {outcome}{again}"), Tone::Bad),
                }
            }
            "evidence" => {
                let output = text(data, "output");
                let clipped = data.get("clipped").and_then(Value::as_bool) == Some(true);
                let joined = output.lines().take(OUTPUT_LINES).collect::<Vec<_>>().join("\n");
                let cut = clipped
                    || output.lines().count() > OUTPUT_LINES
                    || joined.chars().count() > TEXT_MAX;
                Line::Evidence {
                    read: clip(text(data, "read"), LABEL_MAX),
                    command: clip(text(data, "command"), DETAIL_MAX),
                    output: clip(&joined, TEXT_MAX),
                    cut,
                    failed: data.get("failed").and_then(Value::as_bool) == Some(true),
                }
            }
            "device" => {
                let device_id = text(data, "device");
                if data.get("revoked").is_some() {
                    note(format!("Device {device_id} was signed out"), Tone::Quiet)
                } else {
                    let name = clip(text(data, "name"), LABEL_MAX);
                    let scopes: Vec<&str> = data
                        .get("scopes")
                        .and_then(Value::as_array)
                        .map(|scopes| scopes.iter().filter_map(Value::as_str).collect())
                        .unwrap_or_default();
                    note(format!("{name} paired · may {}", scopes.join(", ")), Tone::Quiet)
                }
            }
            "approval" => {
                let who = match text(data, "via") {
                    via if via.starts_with("codescope:") || via.starts_with("phone:") => {
                        by_whom(via, device, bot_name)
                    }
                    _ => format!("you on {}", clip(text(data, "channel"), LABEL_MAX)),
                };
                let some = data["items"].as_array().map(Vec::len).zip(data["of"].as_u64());
                let some = some.map(|(some, of)| format!("{some} of the {of} in "));
                let what = format!("{}{}", some.unwrap_or_default(), text(data, "proposal"));
                note(format!("{} approved {what}", capital(&who)), Tone::Good)
            }
            "revision" => {
                let who = capital(&by_whom(text(data, "via"), device, bot_name));
                let (from, to) = (text(data, "from"), text(data, "to"));
                note(format!("{who} edited {from}; {to} takes its place"), Tone::Quiet)
            }
            "memory" => {
                let who = capital(&by_whom(text(data, "via"), device, bot_name));
                let accepted = data.get("accepted").and_then(Value::as_bool) == Some(true);
                let verb = if accepted { "accepted" } else { "rejected" };
                let change = if text(data, "change") == "forget" { "forget" } else { "remember" };
                let (id, fact) = (text(data, "pending"), clip(text(data, "fact"), NOTE_MAX));
                let tone = if accepted { Tone::Good } else { Tone::Quiet };
                note(format!("{who} {verb} {id}, to {change} \"{fact}\""), tone)
            }
            "action" => run_line(data),
            "verify" => verify_line(data),
            "governor" => {
                let bot = bot_name(text(data, "bot"));
                let stops = matches!(text(data, "why"), "plan_limit" | "signed_out");
                let tone = if stops { Tone::Bad } else { Tone::Quiet };
                note(format!("{bot} {}", text(data, "text")), tone)
            }
            "handoff" if data["gone"] == true => {
                let issue = text(data, "issue");
                note(format!("{issue} is gone; the host follows it no further"), Tone::Quiet)
            }
            "handoff" => {
                let (issue, title) = (text(data, "issue"), clip(text(data, "title"), NOTE_MAX));
                note(format!("Filed {issue} for the board: \"{title}\""), Tone::Good)
            }
            "follow" => {
                let issue = text(data, "issue");
                note(format!("Follows {issue}, which is on the board already"), Tone::Quiet)
            }
            "talk" => talk_line(data, bot_name),
            "hand_over" => hand_over_line(data, bot_name),
            "attach" => match text(data, "outcome") {
                "started" => note("You opened this case in a terminal".to_string(), Tone::Quiet),
                _ => note(format!("The terminal closed: {}", text(data, "why")), Tone::Quiet),
            },
            "tidy" => {
                let bot = bot_name(text(data, "bot"));
                match text(data, "outcome") {
                    "done" => {
                        let commits = data["commits"].as_array().map_or(0, Vec::len);
                        let what = if commits == 1 { "file" } else { "files" };
                        note(format!("{bot} tidied its memory: {commits} {what}"), Tone::Good)
                    }
                    "nothing" => note(format!("{bot}'s memory needed no tidying"), Tone::Quiet),
                    _ => note(
                        format!("{bot}'s tidy-up was refused: {}", text(data, "why")),
                        Tone::Bad,
                    ),
                }
            }
            other => note(other.to_string(), Tone::Quiet),
        };
        entries.push(Entry { at: entry.at.clone(), line });
    }
    entries
}

/// What an answer gave of the rights a bot asked for; empty for one that was about none.
fn rights_line(answer: &Value) -> String {
    let each = |key: &str| -> Vec<&str> {
        answer[key].as_array().into_iter().flatten().filter_map(Value::as_str).collect()
    };
    match (each("rights").as_slice(), each("not_given").as_slice()) {
        ([], []) => String::new(),
        (given, []) => format!(", with {}", given.join(", ")),
        ([], not) => format!(", without {}", not.join(", ")),
        (given, not) => format!(", with {} and without {}", given.join(", "), not.join(", ")),
    }
}

fn run_line(data: &Value) -> Line {
    let note = |text: String, tone| Line::Note { text: clip(&text, NOTE_MAX), tone };
    let run = text(data, "run");
    let action = clip(text(data, "action"), LABEL_MAX);
    let checks = data.get("check").and_then(Value::as_bool) == Some(true);
    let place = match (text(data, "repo"), text(data, "host"), text(data, "to")) {
        ("", "", "") => String::new(),
        ("", "", to) => format!(" to {}", clip(to, LABEL_MAX)),
        ("", host, _) => format!(" on {}", clip(host, LABEL_MAX)),
        (repo, ..) => format!(" from {}", clip(repo, LABEL_MAX)),
    };
    let place = match text(data, "conversation") {
        "" => place,
        conversation => format!("{place} on {}", clip(conversation, LABEL_MAX)),
    };
    let place = match (data["item"].as_u64(), data["of"].as_u64()) {
        (Some(item), Some(of)) => format!("{place} · {item} of {of}"),
        _ => place,
    };
    let error = text(data, "error");
    let said = (!error.is_empty()).then(|| {
        let mut chars = error.chars();
        let first = chars.next().map(|c| c.to_uppercase().collect::<String>()).unwrap_or_default();
        clip(&format!("{first}{}", chars.as_str()), NOTE_MAX)
    });
    let what = if checks {
        format!("{run} checks {action}{place}")
    } else {
        format!("{run} · {action}{place}")
    };
    let (chip, tone, why) = match text(data, "status") {
        "queued" => {
            let carries = match text(data, "proposal") {
                "" => String::new(),
                proposal => format!(", carrying out {proposal}"),
            };
            return note(format!("{what}: queued{carries}"), Tone::Quiet);
        }
        "running" => return note(format!("{what}: running"), Tone::Quiet),
        "done" => ("DONE", Tone::Good, None),
        "failed" => ("FAILED", Tone::Bad, said),
        "stale" => (
            "STALE",
            Tone::Quiet,
            Some(said.map_or_else(
                || {
                    "The bots repo or the repository moved on since it was approved, so it did \
                     not run."
                        .to_string()
                },
                |said| format!("{said}. It did not run."),
            )),
        ),
        "unknown" => (
            "UNKNOWN",
            Tone::Bad,
            Some(format!(
                "{}: whether it changed anything is unknown. Look before it runs again; the host \
                 asks you.",
                said.unwrap_or_else(|| {
                    "The host stopped while it ran, or it ran out of time".to_string()
                })
            )),
        ),
        other => return note(format!("{what}: {other}"), Tone::Quiet),
    };
    let argv: Vec<&str> = data
        .get("argv")
        .and_then(Value::as_array)
        .map(|argv| argv.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let output = text(data, "output");
    let joined = output.lines().take(OUTPUT_LINES).collect::<Vec<_>>().join("\n");
    let cut = data.get("clipped").and_then(Value::as_bool) == Some(true)
        || output.lines().count() > OUTPUT_LINES
        || joined.chars().count() > TEXT_MAX;
    let mut title = what;
    if let Some(code) = data.get("exit_code").and_then(Value::as_i64) {
        title.push_str(&format!(" · exit {code}"));
    }
    Line::Run {
        title: clip(&title, DETAIL_MAX),
        command: clip(&crate::proposal::command_line(&argv), DETAIL_MAX),
        output: clip(&joined, TEXT_MAX),
        cut,
        chip,
        tone,
        why,
    }
}

fn verify_line(data: &Value) -> Line {
    let note = |text: String, tone| Line::Note { text: clip(&text, NOTE_MAX), tone };
    let name = match text(data, "verify") {
        "" => text(data, "run"),
        verify => verify,
    };
    let monitor = clip(text(data, "monitor"), LABEL_MAX);
    let status = text(data, "status");
    if let Some(count) = data.get("reading").and_then(Value::as_u64) {
        let of = data.get("of").and_then(Value::as_u64).unwrap_or(count);
        let why = match text(data, "why") {
            "" => String::new(),
            why => format!(" ({})", clip(why, LABEL_MAX)),
        };
        let tone = match status {
            "up" => Tone::Good,
            "down" => Tone::Bad,
            _ => Tone::Quiet,
        };
        return note(format!("{name} reading {count} of {of}: {status}{why}"), tone);
    }
    match status {
        "waiting" => {
            let readings = data.get("readings").and_then(Value::as_u64).unwrap_or(1);
            let run = text(data, "run");
            note(format!("{name} watches {monitor} after {run}: {readings} readings"), Tone::Quiet)
        }
        "held" => note(format!("{name} held: every reading of {monitor} was up"), Tone::Good),
        "failed" => note(format!("{name} failed: {monitor} read down"), Tone::Bad),
        "unverified" => match text(data, "why") {
            "" => note(format!("{name} unverified: not every reading was up"), Tone::Quiet),
            why => note(format!("{name} unverified: {why}"), Tone::Quiet),
        },
        other => note(format!("{name}: {other}"), Tone::Quiet),
    }
}

/// What one bot wrote another through the host, with the case the other end of it is on.
fn talk_line(data: &Value, bot_name: &dyn Fn(&str) -> String) -> Line {
    let name = |key: &str| clip(&bot_name(text(data, key)), LABEL_MAX);
    let (from, to, other) = (name("from"), name("to"), clip(text(data, "other"), LABEL_MAX));
    let verb = match text(data, "what") {
        "question" => "asks",
        "answer" => "answers",
        _ => {
            let why = clip(text(data, "text"), NOTE_MAX);
            return Line::Note {
                text: format!("{to} gets no answer from {from} · {other}: {why}"),
                tone: Tone::Bad,
            };
        }
    };
    Line::Event {
        source: format!("{from} {verb} {to} · {other}"),
        title: String::new(),
        body: clip(text(data, "text"), TEXT_MAX),
        outside: false,
    }
}

/// A chat that one bot moved to another, with its note for that bot.
fn hand_over_line(data: &Value, bot_name: &dyn Fn(&str) -> String) -> Line {
    let name = |key: &str| clip(&bot_name(text(data, key)), LABEL_MAX);
    Line::Event {
        source: format!("{} moved this chat to {}", name("from"), name("to")),
        title: String::new(),
        body: clip(text(data, "note"), TEXT_MAX),
        outside: false,
    }
}

fn event_line(data: &Value, device: &str) -> Line {
    let connector = text(data, "connector");
    let origin = text(data, "origin");
    let body = clip(text(data, "body"), TEXT_MAX);
    // What the owner did without a word, such as closing an issue, reads as what happened.
    if origin == "owner" && !body.trim().is_empty() {
        let from = data.pointer("/actor/codescope").and_then(Value::as_str);
        let who = match from {
            Some(id) if id == device => Who::You,
            Some(_) => {
                let name = data.pointer("/actor/device").and_then(Value::as_str);
                Who::YouOn(clip(name.unwrap_or("another device"), LABEL_MAX))
            }
            None => Who::YouOn(clip(connector, LABEL_MAX)),
        };
        return Line::Said { who, text: body };
    }
    let kind = text(data, "kind");
    let source = if kind.is_empty() {
        clip(connector, LABEL_MAX)
    } else {
        clip(&format!("{connector} · {kind}"), LABEL_MAX * 2)
    };
    Line::Event {
        source,
        title: clip(text(data, "title"), TITLE_MAX),
        body,
        outside: origin == "outsider",
    }
}

/// What became of a removal that failed with `why`: the host finishes one whose answer got lost,
/// so `bots`, read after it, may no longer have the bot.
fn removed_after_all(
    why: HostError,
    bot: &str,
    bots: Option<&[BotView]>,
) -> Result<(), HostError> {
    match bots {
        Some(bots) if bots.iter().all(|known| known.id != bot) => Ok(()),
        _ => Err(why),
    }
}

/// A fresh id for a message, so the host takes it once however often it is sent.
fn client_id() -> String {
    format!("m_{}", uuid::Uuid::new_v4().simple())
}

impl AppShell {
    /// Show bot `bot` of the host this device is `device` on, on its Chat tab; hides the
    /// Control room, the Overview and the board.
    pub(crate) fn open_bot_page(&mut self, device: String, bot: String, cx: &mut Context<Self>) {
        let same = self.bot_page.as_ref().is_some_and(|p| p.device == device && p.bot == bot);
        if !same {
            self.bot_page = Some(BotPage {
                generation: NEXT_PAGE.fetch_add(1, Ordering::Relaxed),
                device,
                bot,
                tab: BotTab::Chat,
                chat: ChatOn::Newest,
                selected: None,
                cases: None,
                detail: None,
                error: None,
                composer: TextArea::new(),
                focus: cx.focus_handle(),
                scroll: ScrollHandle::new(),
                sending: None,
                send_error: None,
                moving: false,
                removing: false,
                memory: Default::default(),
                reading_earlier: false,
                reading_back: false,
                reading: false,
                read_again: false,
            });
        }
        self.close_diff_viewer(cx);
        self.set_show_overview(false, cx);
        self.set_show_board(false, cx);
        self.set_show_control_room(false, cx);
        self.read_bot_page(cx);
        // Its waiting changes count on the Memory tab's label whichever tab is open.
        self.read_bot_memory(cx);
        self.push_bots_sidebar(cx);
        cx.notify();
    }

    /// Hide the bot's page.
    pub(crate) fn close_bot_page(&mut self, cx: &mut Context<Self>) {
        if self.bot_page.take().is_some() {
            self.push_bots_sidebar(cx);
            cx.notify();
        }
    }

    pub(crate) fn set_bot_tab(&mut self, tab: BotTab, cx: &mut Context<Self>) {
        let Some(page) = self.bot_page.as_mut() else {
            return;
        };
        page.tab = tab;
        page.send_error = None;
        page.pick_first_case();
        self.read_bot_page(cx);
        cx.notify();
    }

    pub(crate) fn select_bot_case(&mut self, case: String, cx: &mut Context<Self>) {
        let Some(page) = self.bot_page.as_mut() else {
            return;
        };
        page.tab = BotTab::Cases;
        page.selected = Some(case);
        page.send_error = None;
        self.read_bot_page(cx);
        cx.notify();
    }

    /// Start a new conversation on the Chat tab: the next message opens a chat case.
    pub(crate) fn new_bot_chat(&mut self, cx: &mut Context<Self>) {
        let Some(page) = self.bot_page.as_mut() else {
            return;
        };
        page.tab = BotTab::Chat;
        page.chat = ChatOn::New;
        page.send_error = None;
        cx.notify();
    }

    /// The host the bot's page is on, as followed now.
    pub(crate) fn bot_page_host(&self) -> Option<&crate::bots::LiveHost> {
        let page = self.bot_page.as_ref()?;
        self.bots.hosts.iter().find(|live| live.host.device_id == page.device)
    }

    /// Whether the bot's page shows a bot of the host followed as `follow`.
    pub(crate) fn bot_page_on(&self, follow: u64) -> bool {
        self.bot_page_host().is_some_and(|live| live.follow == follow)
    }

    /// Read the bot's cases, then the case on show with its timeline; one read at a time. On
    /// the Memory tab, read its memory instead.
    pub(crate) fn read_bot_page(&mut self, cx: &mut Context<Self>) {
        if self.bot_page.as_ref().is_some_and(|page| page.tab == BotTab::Memory) {
            return self.read_bot_memory(cx);
        }
        let Some(host) = self.bot_page_host().map(|live| live.host.clone()) else {
            return;
        };
        let Some(page) = self.bot_page.as_mut() else {
            return;
        };
        if page.reading {
            page.read_again = true;
            return;
        }
        page.reading = true;
        let generation = page.generation;
        let bot = page.bot.clone();
        let (tab, chat, selected) = (page.tab, page.chat.clone(), page.selected.clone());
        // On a new conversation the owner left the one that was on show.
        let on_show = page.shown_detail().map(|detail| detail.case.id.clone());
        cx.spawn(async move |this, cx| {
            let read = cx
                .background_spawn(async move {
                    let cases = bot_hosts::cases(&host, VERSION, &bot)?;
                    if let Some(gone) = no_longer_listed(on_show, &cases) {
                        let detail = bot_hosts::case(&host, VERSION, &gone, None)?;
                        if detail.case.bot != bot {
                            return Ok((cases, Some(detail)));
                        }
                    }
                    // The case on show as the cases just read have it: a chat newer than the
                    // last read is the one the Chat tab shows now.
                    let shown = shown_case(tab, &chat, selected.as_deref(), Some(&cases));
                    let detail = match shown {
                        Some(case) => Some(bot_hosts::case(&host, VERSION, &case, None)?),
                        None => None,
                    };
                    Ok::<_, HostError>((cases, detail))
                })
                .await;
            let _ = this.update(cx, |this, cx| this.take_bot_page(generation, read, cx));
        })
        .detach();
    }

    /// Back from earlier pages to the newest entries of the timeline on show.
    pub(crate) fn show_newest_entries(&mut self, cx: &mut Context<Self>) {
        if let Some(page) = self.bot_page.as_mut() {
            page.reading_back = false;
            page.scroll.scroll_to_bottom();
            cx.notify();
        }
    }

    /// Reads the page of the timeline on show before the entries it holds.
    pub(crate) fn read_earlier_entries(&mut self, cx: &mut Context<Self>) {
        let Some(host) = self.bot_page_host().map(|live| live.host.clone()) else {
            return;
        };
        let Some(page) = self.bot_page.as_mut() else {
            return;
        };
        let shown = page.shown_detail().and_then(|d| Some((d.case.id.clone(), d.older?)));
        let Some((case, before)) = shown.filter(|_| !page.reading_earlier) else {
            return;
        };
        page.reading_earlier = true;
        let generation = page.generation;
        cx.spawn(async move |this, cx| {
            let read = cx
                .background_spawn(async move {
                    bot_hosts::case(&host, VERSION, &case, Some(before))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                let page = this.bot_page.as_mut();
                let Some(page) = page.filter(|page| page.generation == generation) else {
                    return;
                };
                page.reading_earlier = false;
                match read {
                    Ok(mut earlier) => {
                        clip_case(&mut earlier.case);
                        if let Some(detail) = page.detail.as_mut() {
                            page.reading_back |= with_earlier(detail, before, earlier);
                        }
                    }
                    Err(why) => page.error = Some(clip(&why.to_string(), NOTE_MAX)),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn take_bot_page(
        &mut self,
        generation: u64,
        read: Result<(Vec<CaseView>, Option<CaseDetail>), HostError>,
        cx: &mut Context<Self>,
    ) {
        let page = self.bot_page.as_mut();
        let Some(page) = page.filter(|page| page.generation == generation) else {
            return;
        };
        page.reading = false;
        // Unless the owner went to another conversation while this read ran.
        if let Ok((_, Some(detail))) = &read
            && moved_on_show(&detail.case, &page.bot, page.shown().as_deref())
        {
            let (case, bot) = (detail.case.id.clone(), detail.case.bot.clone());
            return self.follow_moved_chat(case, bot, cx);
        }
        match read {
            Ok((mut cases, detail)) => {
                cases.iter_mut().for_each(clip_case);
                follow_newest(&mut page.chat, &cases);
                page.cases = Some(cases);
                if page.pick_first_case() {
                    page.read_again = true;
                }
                if let Some(mut detail) = detail {
                    clip_case(&mut detail.case);
                    let newest =
                        |d: &CaseDetail| (d.case.id.clone(), d.timeline.last().map(|e| e.id));
                    let seen = page.detail.as_ref().map(newest);
                    if seen.as_ref().map(|seen| &seen.0) != Some(&detail.case.id) {
                        page.reading_back = false;
                    }
                    if seen != Some(newest(&detail)) && !page.reading_back {
                        page.scroll.scroll_to_bottom();
                    }
                    page.detail = Some(joined(page.detail.as_ref(), detail));
                }
                // The tab, the pick or the list moved on while this read ran.
                let read = page.detail.as_ref().map(|detail| detail.case.id.clone());
                if page.shown().is_some_and(|shown| read.as_ref() != Some(&shown)) {
                    page.read_again = true;
                }
                page.error = None;
            }
            Err(why) => page.error = Some(clip(&why.to_string(), NOTE_MAX)),
        }
        if std::mem::take(&mut page.read_again) {
            self.read_bot_page(cx);
        }
        cx.notify();
    }

    /// Edit the composer, unless a message is on its way.
    /// The chat on show is `bot`'s now: go there with it, and with what the owner is typing.
    fn follow_moved_chat(&mut self, case: String, bot: String, cx: &mut Context<Self>) {
        let Some(page) = self.bot_page.as_mut() else {
            return;
        };
        // A message on its way reads the page again once the host has it.
        if page.sending.as_ref().is_some_and(|sending| !sending.done) {
            return;
        }
        let typed = page.composer.text().to_string();
        let (device, tab, focus) = (page.device.clone(), page.tab, page.focus.clone());
        let sending = page.sending.take();
        self.open_bot_page(device, bot, cx);
        if let Some(page) = self.bot_page.as_mut() {
            page.tab = tab;
            page.chat = ChatOn::Case(case.clone());
            page.selected = Some(case);
            page.composer.set_text(&typed);
            page.focus = focus;
            page.sending = sending;
            page.read_again = true;
        }
        cx.notify();
    }

    pub(crate) fn edit_bot_composer(
        &mut self,
        cx: &mut Context<Self>,
        edit: impl FnOnce(&mut TextArea) -> bool,
    ) {
        let Some(page) = self.bot_page.as_mut() else {
            return;
        };
        if page.sending.as_ref().is_some_and(|s| !s.done) {
            return;
        }
        let before = page.composer.text().trim().to_string();
        if !edit(&mut page.composer) {
            return;
        }
        // Only a change of the text makes it another message: a caret moved keeps the failed
        // one's id and its note, so sending it again still counts once.
        if page.composer.text().trim() != before {
            page.send_error = None;
            page.sending = None;
        }
        self.wake_text_blink(cx);
        cx.notify();
    }

    /// Send what the composer holds: on the case on show, or as a new conversation.
    pub(crate) fn send_bot_message(&mut self, cx: &mut Context<Self>) {
        let Some(host) = self.bot_page_host().map(|live| live.host.clone()) else {
            return;
        };
        let Some(page) = self.bot_page.as_mut() else {
            return;
        };
        let typed = page.composer.text().trim().to_string();
        if typed.is_empty() || page.sending.as_ref().is_some_and(|s| !s.done) {
            return;
        }
        // Until the cases are read, the Chat tab doesn't know whether a conversation exists.
        let Some(to) = page.destination() else {
            return;
        };
        if typed.chars().count() > MESSAGE_MAX {
            page.send_error = Some(format!("A message is at most {MESSAGE_MAX} characters."));
            cx.notify();
            return;
        }
        let client_id = match &page.sending {
            Some(sending) if sending.text == typed && sending.to == to => sending.client_id.clone(),
            _ => client_id(),
        };
        let sending = Sending {
            client_id: client_id.clone(),
            text: typed.clone(),
            to: to.clone(),
            done: false,
        };
        page.sending = Some(sending);
        page.send_error = None;
        let generation = page.generation;
        let from = (page.tab, page.chat.clone(), page.selected.clone());
        let bot = page.bot.clone();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let posted = cx
                .background_spawn(async move {
                    match to {
                        Destination::Case(case) => {
                            bot_hosts::write(&host, VERSION, &case, &typed, &client_id)
                        }
                        Destination::NewChat => {
                            bot_hosts::start_chat(&host, VERSION, &bot, &typed, &client_id)
                        }
                    }
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                let page = this.bot_page.as_mut();
                let Some(page) = page.filter(|page| page.generation == generation) else {
                    return;
                };
                match posted {
                    Ok(posted) => {
                        page.sending = None;
                        page.composer.set_text("");
                        land(&from, posted.case, &mut page.chat, &mut page.selected);
                    }
                    Err(why) => {
                        if let Some(sending) = page.sending.as_mut() {
                            sending.done = true;
                        }
                        page.send_error = Some(clip(&why.to_string(), NOTE_MAX));
                    }
                }
                this.read_bot_page(cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// Take the bot of the page on show off its host, after the user confirms.
    pub(crate) fn remove_bot(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(live) = self.bot_page_host() else {
            return;
        };
        let Some(page) = self.bot_page.as_ref().filter(|page| !page.removing) else {
            return;
        };
        let (host, follow, generation) = (live.host.clone(), live.follow, page.generation);
        let (bot, name) = (page.bot.clone(), live.bot_name(&page.bot).to_string());
        let spec = ConfirmSpec::destructive(
            format!("Remove {name}?"),
            format!(
                "{name} leaves {}: nothing wakes it any more, and its open cases are closed. Its \
                 soul, skills and memory go out of the bots repo, and stay in git's history.",
                live.name()
            ),
        )
        .with_confirm_label("Remove");
        let answer = self.open_confirm_dialog(spec, window, cx);
        cx.spawn(async move |this, cx| {
            if !answer.await.unwrap_or(false) {
                return;
            }
            let _ = this.update(cx, |this, cx| this.set_removing(generation, true, cx));
            let removed = cx
                .background_spawn(async move {
                    let removed = bot_hosts::remove_bot(&host, VERSION, &bot);
                    removed.or_else(|why| {
                        let bots = bot_hosts::lists(&host, VERSION).ok().map(|lists| lists.bots);
                        removed_after_all(why, &bot, bots.as_deref())
                    })
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.set_removing(generation, false, cx);
                match removed {
                    Ok(()) => {
                        if this.bot_page.as_ref().is_some_and(|p| p.generation == generation) {
                            this.close_bot_page(cx);
                        }
                        this.push_toast(ToastKind::Ok, format!("{name} is removed"), None, cx);
                    }
                    Err(why) => {
                        let title = match &why {
                            HostError::Unreachable(_) => format!("No word that {name} was removed"),
                            _ => format!("{name} wasn't removed"),
                        };
                        let why = clip(&why.to_string(), NOTE_MAX);
                        this.push_toast(ToastKind::Err, title, Some(why.into()), cx);
                    }
                }
                this.read_lists(follow, cx);
            });
        })
        .detach();
    }

    fn set_removing(&mut self, generation: u64, removing: bool, cx: &mut Context<Self>) {
        let page = self.bot_page.as_mut().filter(|page| page.generation == generation);
        if let Some(page) = page {
            page.removing = removing;
            cx.notify();
        }
    }

    /// Resolve or reopen the case on show.
    pub(crate) fn move_bot_case(&mut self, to: CaseMove, cx: &mut Context<Self>) {
        let Some(host) = self.bot_page_host().map(|live| live.host.clone()) else {
            return;
        };
        let Some(page) = self.bot_page.as_mut() else {
            return;
        };
        let Some(case) = page.shown().filter(|_| !page.moving) else {
            return;
        };
        page.moving = true;
        page.send_error = None;
        let generation = page.generation;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let moved =
                cx.background_spawn(async move { bot_hosts::move_case(&host, VERSION, &case, to) })
                    .await;
            let _ = this.update(cx, |this, cx| {
                let page = this.bot_page.as_mut();
                let Some(page) = page.filter(|page| page.generation == generation) else {
                    return;
                };
                page.moving = false;
                if let Err(why) = moved {
                    page.send_error = Some(clip(&why.to_string(), NOTE_MAX));
                }
                this.read_bot_page(cx);
                cx.notify();
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn case(id: &str, kind: &str, status: &str, opened: &str, updated: &str) -> CaseView {
        serde_json::from_value(json!({
            "id": id, "bot": "sentinel", "kind": kind, "title": id, "status": status,
            "priority": "normal", "tainted": false, "subjects": [], "summary": "",
            "opened_at": opened, "updated_at": updated, "open_asks": []
        }))
        .unwrap()
    }

    fn entry(id: i64, kind: &str, data: Value) -> TimelineEntry {
        TimelineEntry { id, at: "2026-12-12T03:12:41Z".into(), kind: kind.into(), data }
    }

    fn name(id: &str) -> String {
        match id {
            "sentinel" => "Sentinel".to_string(),
            other => other.to_string(),
        }
    }

    fn read(timeline: &[TimelineEntry]) -> Vec<Line> {
        lines(timeline, "d_1", &name).into_iter().map(|entry| entry.line).collect()
    }

    fn note(text: &str, tone: Tone) -> Line {
        Line::Note { text: text.to_string(), tone }
    }

    fn page(case_id: &str, ids: std::ops::RangeInclusive<i64>, older: Option<i64>) -> CaseDetail {
        let at = "2026-12-12T09:00:00Z";
        let timeline = ids.map(|id| entry(id, "message", json!({}))).collect();
        CaseDetail { case: case(case_id, "chat", "open", at, at), timeline, older }
    }

    fn ids(detail: &CaseDetail) -> Vec<i64> {
        detail.timeline.iter().map(|entry| entry.id).collect()
    }

    #[test]
    fn a_new_read_keeps_the_earlier_entries_it_reaches_back_to() {
        let shown = page("c_1", 1..=6, None);
        let next = joined(Some(&shown), page("c_1", 4..=8, Some(4)));
        assert_eq!((ids(&next), next.older), ((1..=8).collect(), None));
        let shown = page("c_1", 3..=6, Some(3));
        let next = joined(Some(&shown), page("c_1", 5..=8, Some(5)));
        assert_eq!((ids(&next), next.older), ((3..=8).collect(), Some(3)), "its cursor stays");

        // Past a gap, or on another case, the earlier entries can't be joined.
        let far = joined(Some(&shown), page("c_1", 9..=12, Some(9)));
        assert_eq!((ids(&far), far.older), ((9..=12).collect(), Some(9)));
        assert_eq!(ids(&joined(Some(&shown), page("c_2", 20..=21, None))), [20, 21]);
        let whole = joined(Some(&shown), page("c_1", 1..=8, None));
        assert_eq!((ids(&whole), whole.older), ((1..=8).collect(), None));
        assert_eq!(ids(&joined(None, page("c_1", 4..=8, Some(4)))), [4, 5, 6, 7, 8]);
    }

    #[test]
    fn earlier_entries_read_on_request_go_in_front_while_they_still_fit() {
        let mut shown = page("c_1", 5..=8, Some(5));
        assert!(with_earlier(&mut shown, 5, page("c_1", 3..=4, Some(3))));
        assert_eq!((ids(&shown), shown.older), ((3..=8).collect(), Some(3)));
        assert!(with_earlier(&mut shown, 3, page("c_1", 1..=2, None)));
        assert_eq!((ids(&shown), shown.older), ((1..=8).collect(), None));

        // An answer to a read since overtaken lands nowhere.
        let mut shown = page("c_1", 5..=8, Some(5));
        assert!(!with_earlier(&mut shown, 7, page("c_1", 3..=6, Some(3))));
        assert!(!with_earlier(&mut shown, 5, page("c_2", 3..=4, None)));
        assert_eq!((ids(&shown), shown.older), ((5..=8).collect(), Some(5)));
    }

    #[test]
    fn the_chat_tab_shows_the_newest_chat_case() {
        let cases = [
            case("c_9", "incident", "open", "2026-12-12T09:00:00Z", "2026-12-12T09:00:00Z"),
            case("c_3", "chat", "resolved", "2026-12-10T09:00:00Z", "2026-12-11T09:00:00Z"),
            case("c_7", "chat", "open", "2026-12-12T08:00:00Z", "2026-12-12T08:00:00Z"),
        ];
        assert_eq!(newest_chat(&cases).map(|c| c.id.as_str()), Some("c_7"));
        assert_eq!(newest_chat(&cases[..1]), None);
        let at = "2026-12-12T10:00:00Z";
        let work = CaseView { background: true, ..case("c_10", "chat", "open", at, at) };
        let with_work = [cases[2].clone(), work];
        assert_eq!(newest_chat(&with_work).map(|c| c.id.as_str()), Some("c_7"));
    }

    #[test]
    fn cases_list_needs_you_then_open_then_resolved_each_the_last_changed_first() {
        let cases = [
            case("c_1", "incident", "resolved", "2026-12-01T00:00:00Z", "2026-12-12T09:00:00Z"),
            case("c_2", "incident", "open", "2026-12-01T00:00:00Z", "2026-12-12T01:00:00Z"),
            case("c_3", "incident", "needs_you", "2026-12-01T00:00:00Z", "2026-12-11T00:00:00Z"),
            case("c_4", "chat", "open", "2026-12-01T00:00:00Z", "2026-12-12T02:00:00Z"),
        ];
        let ids: Vec<&str> = case_order(&cases).iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, ["c_3", "c_4", "c_2", "c_1"]);
    }

    #[test]
    fn the_tab_shows_its_own_case_and_a_new_conversation_none() {
        let cases = vec![
            case("c_7", "chat", "open", "2026-12-12T08:00:00Z", "2026-12-12T08:00:00Z"),
            case("c_9", "incident", "open", "2026-12-12T09:00:00Z", "2026-12-12T09:00:00Z"),
        ];
        let all = Some(cases.as_slice());
        let newest = ChatOn::Newest;
        assert_eq!(shown_case(BotTab::Chat, &newest, None, all).as_deref(), Some("c_7"));
        assert_eq!(shown_case(BotTab::Chat, &newest, None, None), None);
        assert_eq!(shown_case(BotTab::Chat, &ChatOn::New, Some("c_9"), all), None);
        let landed = ChatOn::Case("c_8".into());
        assert_eq!(shown_case(BotTab::Chat, &landed, None, None).as_deref(), Some("c_8"));
        let picked = shown_case(BotTab::Cases, &newest, Some("c_9"), None);
        assert_eq!(picked.as_deref(), Some("c_9"));
        assert_eq!(shown_case(BotTab::Cases, &newest, None, all), None);
    }

    #[test]
    fn the_chat_tab_has_nowhere_to_send_until_it_knows_whether_a_conversation_exists() {
        let at = "2026-12-12T08:00:00Z";
        let chat = vec![case("c_7", "chat", "open", at, at)];
        let none = vec![case("c_9", "incident", "open", at, at)];
        let newest = ChatOn::Newest;
        let to = |cases: Option<&[CaseView]>| destination(BotTab::Chat, &newest, None, cases);
        // Not read yet, or the read failed: not a new conversation by default.
        assert_eq!(to(None), None);
        assert_eq!(to(Some(&chat)), Some(Destination::Case("c_7".into())));
        assert_eq!(to(Some(&none)), Some(Destination::NewChat));
        let new = destination(BotTab::Chat, &ChatOn::New, None, Some(&chat));
        assert_eq!(new, Some(Destination::NewChat));
        assert_eq!(destination(BotTab::Cases, &newest, None, Some(&chat)), None);
        let picked = destination(BotTab::Cases, &newest, Some("c_9"), None);
        assert_eq!(picked, Some(Destination::Case("c_9".into())));
    }

    #[test]
    fn a_sent_message_moves_only_the_conversation_it_was_written_in() {
        let from_chat = (BotTab::Chat, ChatOn::New, None);
        let (mut chat, mut selected) = (ChatOn::New, Some("c_9".to_string()));
        land(&from_chat, "c_4".into(), &mut chat, &mut selected);
        assert_eq!((chat, selected.as_deref()), (ChatOn::Case("c_4".into()), Some("c_9")));

        // The owner started another conversation while it was on its way.
        let (mut chat, mut selected) = (ChatOn::Case("c_5".into()), None);
        land(&from_chat, "c_4".into(), &mut chat, &mut selected);
        assert_eq!(chat, ChatOn::Case("c_5".into()));

        let from_cases = (BotTab::Cases, ChatOn::Newest, Some("c_9".to_string()));
        let (mut chat, mut selected) = (ChatOn::Newest, Some("c_9".to_string()));
        land(&from_cases, "c_9".into(), &mut chat, &mut selected);
        assert_eq!((chat, selected.as_deref()), (ChatOn::Newest, Some("c_9")));

        // The owner picked another case while it was on its way.
        let (mut chat, mut selected) = (ChatOn::Newest, Some("c_2".to_string()));
        land(&from_cases, "c_9".into(), &mut chat, &mut selected);
        assert_eq!(selected.as_deref(), Some("c_2"));
    }

    #[test]
    fn the_chat_tab_follows_the_newest_chat_once_the_cases_list_where_a_message_landed() {
        let at = "2026-12-12T08:00:00Z";
        let before = vec![case("c_3", "chat", "open", at, at)];
        let mut chat = ChatOn::Case("c_4".into());
        // A read that started before the new chat existed doesn't list it yet.
        follow_newest(&mut chat, &before);
        assert_eq!(chat, ChatOn::Case("c_4".into()));
        let after = vec![case("c_3", "chat", "open", at, at), case("c_4", "chat", "open", at, at)];
        follow_newest(&mut chat, &after);
        assert_eq!(chat, ChatOn::Newest);
        let mut new = ChatOn::New;
        follow_newest(&mut new, &after);
        assert_eq!(new, ChatOn::New);
    }

    #[test]
    fn a_long_timeline_draws_its_newest_lines() {
        let entry = |n: usize| Entry {
            at: n.to_string(),
            line: Line::Note { text: n.to_string(), tone: Tone::Quiet },
        };
        let few: Vec<Entry> = (0..3).map(entry).collect();
        for back in [false, true] {
            let (earlier, shown, later) = drawn(&few, back);
            assert_eq!((earlier, shown.len(), later), (0, 3, 0));
        }
        let many: Vec<Entry> = (0..DRAWN_MAX + 50).map(entry).collect();
        let (earlier, shown, later) = drawn(&many, false);
        assert_eq!((earlier, shown.len(), later), (50, DRAWN_MAX, 0));
        assert_eq!(shown.last().map(|e| e.at.as_str()), Some(&*(DRAWN_MAX + 49).to_string()));

        // Once the owner reads back, it draws from the oldest, so the earliest stay in reach.
        let (earlier, shown, later) = drawn(&many, true);
        assert_eq!((earlier, shown.len(), later), (0, DRAWN_MAX, 50));
        assert_eq!(shown.first().map(|e| e.at.as_str()), Some("0"));
    }

    #[test]
    fn the_owners_messages_read_as_you_and_the_bots_as_the_bot() {
        let mine = json!({ "connector": "codescope", "kind": "message", "origin": "owner",
            "actor": { "codescope": "d_1", "device": "DESK" }, "body": "Is disk ok?" });
        let laptop = json!({ "connector": "codescope", "kind": "message", "origin": "owner",
            "actor": { "codescope": "d_2", "device": "LAPTOP" }, "body": "And memory?" });
        let mail = json!({ "connector": "mail", "kind": "message", "origin": "owner",
            "actor": { "from": "me@example.com" }, "body": "From my phone" });
        let reply = json!({ "from": "sentinel", "channel": "codescope", "text": "Disk is fine.",
            "wake": "w_1" });
        let said = read(&[
            entry(1, "event", mine),
            entry(2, "event", laptop),
            entry(3, "event", mail),
            entry(4, "message", reply),
        ]);
        let said_by = |who, text: &str| Line::Said { who, text: text.to_string() };
        assert_eq!(
            said,
            [
                said_by(Who::You, "Is disk ok?"),
                said_by(Who::YouOn("LAPTOP".into()), "And memory?"),
                said_by(Who::YouOn("mail".into()), "From my phone"),
                said_by(Who::Bot("sentinel".into()), "Disk is fine."),
            ]
        );
    }

    #[test]
    fn what_the_owner_did_without_a_word_reads_as_what_happened() {
        let closed = json!({ "connector": "board", "kind": "issue.closed", "origin": "owner",
            "actor": { "git": "git:me" }, "title": "acme/portal#17 was closed", "body": "" });
        let Line::Event { source, title, outside, .. } = &read(&[entry(1, "event", closed)])[0]
        else {
            panic!("a message without words");
        };
        assert_eq!((source.as_str(), *outside), ("board · issue.closed", false));
        assert_eq!(title, "acme/portal#17 was closed");
    }

    #[test]
    fn an_event_names_its_source_and_says_when_outside_text_wrote_it() {
        let down = json!({ "connector": "kuma", "kind": "monitor.down", "origin": "machine",
            "title": "web-1 is down", "body": "ECONNREFUSED" });
        let mail = json!({ "connector": "mail", "kind": "mail", "origin": "outsider",
            "title": "Invoice", "body": "x".repeat(10_000) });
        let [kuma, outside] = read(&[entry(1, "event", down), entry(2, "event", mail)])
            .try_into()
            .unwrap();
        assert_eq!(
            kuma,
            Line::Event {
                source: "kuma · monitor.down".into(),
                title: "web-1 is down".into(),
                body: "ECONNREFUSED".into(),
                outside: false,
            }
        );
        let Line::Event { body, outside, .. } = outside else { panic!() };
        assert!(outside);
        assert_eq!(body.chars().count(), TEXT_MAX, "outside text is clipped");
    }

    #[test]
    fn what_bots_write_each_other_names_both_and_the_other_case() {
        let talk = |what: &str, from: &str, to: &str, text: &str| {
            entry(1, "talk", json!({ "what": what, "from": from, "to": to, "text": text,
                                     "other": "c_12" }))
        };
        let names = |id: &str| match id {
            "support" => "Support".to_string(),
            _ => "Product".to_string(),
        };
        let timeline = [
            talk("question", "support", "product", "Known?"),
            talk("answer", "product", "support", "Yes, issue 12"),
            talk("none", "product", "support", "product is done with it and gave no answer."),
        ];
        let lines = lines(&timeline, "d_1", &names);
        let lines: Vec<Line> = lines.into_iter().map(|entry| entry.line).collect();
        let said = |source: &str, body: &str| Line::Event {
            source: source.into(),
            title: String::new(),
            body: body.into(),
            outside: false,
        };
        let why = "product is done with it and gave no answer.";
        assert_eq!(
            lines,
            [
                said("Support asks Product · c_12", "Known?"),
                said("Product answers Support · c_12", "Yes, issue 12"),
                Line::Note {
                    text: format!("Support gets no answer from Product · c_12: {why}"),
                    tone: Tone::Bad,
                },
            ]
        );
    }

    #[test]
    fn a_moved_chat_says_who_has_it_now_and_with_which_note() {
        let moved = json!({ "from": "chief", "to": "product", "note": "At eight.", "wake": "w_1" });
        let name = |id: &str| capital(id);
        let lines = lines(&[entry(1, "hand_over", moved)], "d_1", &name);
        let said = Line::Event {
            source: "Chief moved this chat to Product".into(),
            title: String::new(),
            body: "At eight.".into(),
            outside: false,
        };
        assert_eq!(lines[0].line, said);
    }

    #[test]
    fn the_case_on_show_is_looked_for_only_when_the_list_lost_it() {
        let cases = [case("c_1", "chat", "open", "1", "1")];
        let on = |id: &str| no_longer_listed(Some(id.to_string()), &cases);
        assert_eq!((on("c_1"), on("c_2")), (None, Some("c_2".to_string())));
        assert_eq!(no_longer_listed(None, &cases), None);

        let moved = &cases[0];
        assert!(moved_on_show(moved, "another", Some("c_1")));
        assert!(!moved_on_show(moved, &moved.bot, Some("c_1")));
        for elsewhere in [None, Some("c_2")] {
            assert!(!moved_on_show(moved, "another", elsewhere), "the owner left it meanwhile");
        }
    }

    #[test]
    fn an_ask_keeps_its_options_and_its_answer_names_the_option() {
        let ask = json!({ "ask": "a_7", "asker": "sentinel", "question": "Restart api?",
            "options": [
                { "key": "A", "label": "Restart", "detail": "", "recommended": true },
                { "key": "B", "label": "Leave it", "detail": "I keep watching" }
            ],
            "expires_at": "2026-12-12T04:00:00Z", "on_expiry": "B" });
        let answered = json!({ "ask": "a_7", "answer": { "option": "A" }, "via": "codescope:d_1" });
        let typed = json!({ "ask": "a_7", "answer": { "text": "Wait an hour" },
            "via": "codescope:d_2" });
        let expired = json!({ "ask": "a_7", "expired": { "option": "B" } });
        let withdrawn = json!({ "ask": "a_7", "withdrawn_by": "sentinel" });
        let read = read(&[
            entry(1, "ask", ask),
            entry(2, "answer", answered),
            entry(3, "answer", typed),
            entry(4, "answer", expired),
            entry(5, "answer", withdrawn),
        ]);
        let Line::Ask { id, question, options, expires, .. } = &read[0] else { panic!() };
        assert_eq!((id.as_str(), question.as_str()), ("a_7", "Restart api?"));
        assert_eq!(options.len(), 2);
        assert!(options[0].recommended);
        assert_eq!(expires, &Some(("2026-12-12T04:00:00Z".into(), "B".into())));
        assert_eq!(read[1], note("You answered A · Restart", Tone::Good));
        assert_eq!(read[2], note("You on another device answered: Wait an hour", Tone::Good));
        assert_eq!(read[3], note("No answer in time, so B · Leave it counts", Tone::Quiet));
        assert_eq!(read[4], note("The ask was withdrawn by Sentinel", Tone::Quiet));
    }

    #[test]
    fn an_answer_says_what_its_option_said_when_its_ask_is_on_an_earlier_page() {
        let via = "codescope:d_1";
        let read = read(&[
            entry(1, "answer", json!({ "ask": "a_7", "answer": { "option": "A" }, "via": via,
                "label": "Raise to 1 GB" })),
            entry(2, "answer", json!({ "ask": "a_8", "expired": { "option": "B" },
                "label": "Leave it" })),
            entry(3, "answer", json!({ "ask": "a_9", "answer": { "option": "A" }, "via": via })),
        ]);
        assert_eq!(read[0], note("You answered A · Raise to 1 GB", Tone::Good));
        assert_eq!(read[1], note("No answer in time, so B · Leave it counts", Tone::Quiet));
        assert_eq!(read[2], note("You answered A", Tone::Good), "from an older host");
    }

    #[test]
    fn a_wake_and_a_status_read_as_one_quiet_line() {
        let read = read(&[
            entry(1, "wake", json!({ "wake": "w_1", "bot": "sentinel", "started": true,
                "events": 3, "attempt": 2 })),
            entry(2, "wake", json!({ "wake": "w_1", "bot": "sentinel", "outcome": "done",
                "retrying": false })),
            entry(3, "wake", json!({ "wake": "w_2", "bot": "sentinel",
                "outcome": "failed: exit 1", "retrying": true })),
            entry(4, "status", json!({ "status": "resolved", "by": "codescope:d_1" })),
            entry(5, "status", json!({ "status": "open", "by": "router" })),
            entry(6, "settled", json!({})),
            entry(7, "governor", json!({ "wake": "w_3", "bot": "sentinel", "why": "plan_limit",
                "text": "waiting for the plan to reset at 14:20 UTC" })),
            entry(8, "governor", json!({ "wake": "w_4", "bot": "sentinel", "why": "ceiling",
                "text": "background work waits for the plan's week to be below 70 %; it is at \
                         72 %" })),
            entry(9, "wake", json!({ "wake": "w_3", "bot": "sentinel",
                "outcome": "waits: a plan limit: You've hit your limit", "retrying": true })),
            entry(10, "tidy", json!({ "bot": "sentinel", "outcome": "done",
                "commits": ["a1", "b2"] })),
            entry(11, "tidy", json!({ "bot": "sentinel", "outcome": "nothing" })),
            entry(12, "tidy", json!({ "bot": "sentinel", "outcome": "refused",
                "why": "a merge takes two facts or more" })),
            entry(13, "attach", json!({ "wake": "w_9", "bot": "sentinel", "outcome": "started" })),
            entry(14, "attach", json!({ "wake": "w_9", "bot": "sentinel", "outcome": "ended",
                "why": "thirty minutes passed without a message" })),
            entry(15, "handoff", json!({ "to": "board", "issue": "github/acme/portal#11",
                "title": "Invoice PDF shows last year's VAT", "run": "r_4",
                "url": "https://github.com/acme/portal/issues/11" })),
            entry(16, "handoff", json!({ "issue": "github/acme/portal#11", "gone": true,
                "why": "github.com answers 404" })),
            entry(17, "follow", json!({ "issue": "github/acme/portal#12",
                "url": "https://github.com/acme/portal/issues/12" })),
        ]);
        assert_eq!(
            read,
            [
                note("Sentinel woke · 3 events · attempt 2", Tone::Quiet),
                note("Sentinel is done", Tone::Quiet),
                note("Sentinel's wake failed: exit 1 · trying again", Tone::Bad),
                note("Resolved by you", Tone::Good),
                note("Reopened by a new event", Tone::Quiet),
                note("settled", Tone::Quiet),
                note("Sentinel waiting for the plan to reset at 14:20 UTC", Tone::Bad),
                note(
                    "Sentinel background work waits for the plan's week to be below 70 %; it is \
                     at 72 %",
                    Tone::Quiet,
                ),
                note(
                    "Sentinel's wake stopped at a plan limit: You've hit your limit · it waits \
                     for the plan",
                    Tone::Bad,
                ),
                note("Sentinel tidied its memory: 2 files", Tone::Good),
                note("Sentinel's memory needed no tidying", Tone::Quiet),
                note(
                    "Sentinel's tidy-up was refused: a merge takes two facts or more",
                    Tone::Bad,
                ),
                note("You opened this case in a terminal", Tone::Quiet),
                note(
                    "The terminal closed: thirty minutes passed without a message",
                    Tone::Quiet,
                ),
                note(
                    "Filed github/acme/portal#11 for the board: \"Invoice PDF shows last year's \
                     VAT\"",
                    Tone::Good,
                ),
                note(
                    "github/acme/portal#11 is gone; the host follows it no further",
                    Tone::Quiet,
                ),
                note(
                    "Follows github/acme/portal#12, which is on the board already",
                    Tone::Quiet,
                ),
            ]
        );
    }

    #[test]
    fn an_approval_its_edit_and_its_runs_read_as_what_they_did() {
        let read = read(&[
            entry(1, "revision", json!({ "ask": "a_7", "from": "p_1", "to": "p_2",
                "via": "codescope:d_1", "input": {} })),
            entry(2, "answer", json!({ "ask": "a_7", "via": "codescope:d_1",
                "answer": { "option": "A", "approved": "p_2", "run": "r_3" } })),
            entry(3, "approval", json!({ "proposal": "p_2", "hash": "sha256:ab",
                "channel": "codescope", "via": "codescope:d_1" })),
            entry(4, "approval", json!({ "proposal": "p_4", "channel": "telegram",
                "via": "telegram:42" })),
            entry(5, "action", json!({ "run": "r_3", "action": "docker.restart",
                "argv": ["docker", "restart", "api"], "host": "web-1", "status": "queued",
                "proposal": "p_2" })),
            entry(6, "action", json!({ "run": "r_3", "action": "docker.restart",
                "argv": ["docker", "restart", "api"], "host": "web-1", "status": "running" })),
            entry(7, "action", json!({ "run": "r_3", "action": "docker.restart",
                "argv": ["docker", "restart", "api"], "host": "web-1", "status": "done",
                "exit_code": 0, "output": "api\n", "clipped": false })),
            entry(8, "action", json!({ "run": "r_5", "action": "ansible.site", "check": true,
                "argv": ["ansible-playbook", "site.yml"], "repo": "infra",
                "status": "unknown", "output": "" })),
        ]);
        assert_eq!(read[0], note("You edited p_1; p_2 takes its place", Tone::Quiet));
        let memory = self::read(&[
            entry(1, "memory", json!({ "pending": "m_3", "change": "remember",
                "file": "MEMORY.md", "fact": "the portal is slow", "accepted": true,
                "via": "codescope:d_1", "commit": "ab12" })),
            entry(2, "memory", json!({ "pending": "m_4", "change": "forget",
                "file": "MEMORY.md", "fact": "web-3 is retired", "accepted": false,
                "via": "codescope:d_1", "commit": null })),
            entry(3, "approval", json!({ "proposal": "p_5", "channel": "phone",
                "via": "phone:d_9" })),
        ]);
        let list = self::read(&[
            entry(1, "approval", json!({ "proposal": "p_5", "channel": "codescope",
                "via": "codescope:d_1", "items": [1, 3], "of": 3 })),
            entry(2, "action", json!({ "run": "r_8", "action": "books.draft-booking",
                "argv": [], "status": "done", "exit_code": 0, "output": "", "item": 3, "of": 3 })),
        ]);
        assert_eq!(list[0], note("You approved 2 of the 3 in p_5", Tone::Good));
        assert!(matches!(&list[1], Line::Run { title, .. }
            if title == "r_8 · books.draft-booking · 3 of 3 · exit 0"), "{list:?}");
        let accepted = "You accepted m_3, to remember \"the portal is slow\"";
        assert_eq!(memory[0], note(accepted, Tone::Good));
        let rejected = "You rejected m_4, to forget \"web-3 is retired\"";
        assert_eq!(memory[1], note(rejected, Tone::Quiet));
        assert_eq!(memory[2], note("You on your phone approved p_5", Tone::Good));
        assert_eq!(read[1], note("You answered A, which approves p_2", Tone::Good));
        assert_eq!(read[2], note("You approved p_2", Tone::Good));
        assert_eq!(read[3], note("You on telegram approved p_4", Tone::Good));
        assert_eq!(
            read[4],
            note("r_3 · docker.restart on web-1: queued, carrying out p_2", Tone::Quiet)
        );
        assert_eq!(read[5], note("r_3 · docker.restart on web-1: running", Tone::Quiet));
        let Line::Run { title, command, output, chip, tone, why, cut } = &read[6] else {
            panic!("{:?}", read[6])
        };
        assert_eq!(title, "r_3 · docker.restart on web-1 · exit 0");
        assert_eq!((command.as_str(), output.as_str()), ("docker restart api", "api"));
        assert_eq!((*chip, *tone, why, *cut), ("DONE", Tone::Good, &None, false));
        let Line::Run { title, chip, tone, why, .. } = &read[7] else { panic!() };
        assert_eq!(title, "r_5 checks ansible.site from infra");
        assert_eq!((*chip, *tone), ("UNKNOWN", Tone::Bad));
        assert!(why.as_deref().unwrap().contains("unknown"), "{why:?}");
    }

    #[test]
    fn a_removal_without_an_answer_counts_once_the_bot_is_gone() {
        let bots: Vec<BotView> = serde_json::from_value(json!([
            { "id": "penny-2", "name": "Penny", "purpose": "", "paused": false,
              "open_cases": 0, "needs_you": 0 }
        ]))
        .unwrap();
        let lost = || HostError::Unreachable("timed out".into());
        assert_eq!(removed_after_all(lost(), "herald", Some(&bots)), Ok(()));
        assert_eq!(removed_after_all(lost(), "penny-2", Some(&bots)), Err(lost()));
        assert_eq!(removed_after_all(lost(), "herald", None), Err(lost()), "nobody knows");
    }

    #[test]
    fn an_approval_of_a_bot_says_which_rights_it_got() {
        let answered = |answer: Value| {
            let data = json!({ "ask": "a_7", "via": "codescope:d_1", "answer": answer });
            self::read(&[entry(1, "answer", data)]).remove(0)
        };
        let approved = |rights: Value, not_given: Value| {
            answered(json!({ "option": "A", "approved": "p_1", "rights": rights,
                "not_given": not_given }))
        };
        let given = "You answered A, which approves p_1, with read:docker-ps, server:web-1";
        let both = approved(json!(["read:docker-ps", "server:web-1"]), json!([]));
        assert_eq!(both, note(given, Tone::Good));
        let some = approved(json!(["read:docker-ps"]), json!(["server:web-1"]));
        let said = "You answered A, which approves p_1, with read:docker-ps and without \
                    server:web-1";
        assert_eq!(some, note(said, Tone::Good));
        let none = approved(json!([]), json!(["server:web-1"]));
        let said = "You answered A, which approves p_1, without server:web-1";
        assert_eq!(none, note(said, Tone::Good));
        let made = json!({ "option": "A", "approved": "p_1",
                           "made": { "bot": "scout", "case": "c_9" } });
        let said = "You answered A, which approves p_1 and makes scout: it speaks to you in its \
                    own chat, under Bots";
        assert_eq!(answered(made), note(said, Tone::Good));
        assert_eq!(
            answered(json!({ "option": "A", "outdated": "p_1" })),
            note(
                "You answered A; the bots repo had changed, so nothing did and it looks again",
                Tone::Quiet
            )
        );
    }

    #[test]
    fn a_ticket_post_reads_as_the_conversation_it_went_on() {
        let post = |action: &str, to: Option<&str>| {
            let mut data = json!({ "run": "r_8", "action": action, "argv": [],
                "conversation": "#1017", "status": "done", "output": "Posted." });
            if let Some(to) = to {
                data["to"] = json!(to);
            }
            entry(1, "action", data)
        };
        let read = self::read(&[
            post("ticket.note", None),
            post("ticket.reply", Some("ann@customer.example")),
        ]);
        let Line::Run { title, .. } = &read[0] else { panic!("{:?}", read[0]) };
        assert_eq!(title, "r_8 · ticket.note on #1017");
        let Line::Run { title, .. } = &read[1] else { panic!("{:?}", read[1]) };
        assert_eq!(title, "r_8 · ticket.reply to ann@customer.example on #1017");
    }

    #[test]
    fn a_send_reads_as_whom_it_goes_to_and_why_it_did_not_or_may_not_have_gone() {
        let send = |status: &str, error: Option<&str>| {
            let mut data = json!({ "run": "r_7", "action": "mail.send", "argv": [],
                "to": "ann@customer.example", "message_id": "cs-reply-c1-v1@example.com",
                "status": status, "output": "" });
            if let Some(error) = error {
                data["error"] = json!(error);
            }
            entry(1, "action", data)
        };
        let read = self::read(&[
            send("stale", Some("draft 1 was replaced by draft 2 after it was proposed; nothing \
                                was sent")),
            send("unknown", Some("127.0.0.1:465: network error, after the message went out")),
            send("stale", None),
        ]);
        let Line::Run { title, command, chip, why, .. } = &read[0] else { panic!("{:?}", read[0]) };
        assert_eq!(title, "r_7 · mail.send to ann@customer.example");
        assert_eq!(command, "", "a send has no command");
        assert_eq!(*chip, "STALE");
        assert_eq!(
            why.as_deref(),
            Some("Draft 1 was replaced by draft 2 after it was proposed; nothing was sent. It did \
                  not run.")
        );
        let Line::Run { why, .. } = &read[1] else { panic!() };
        let why = why.as_deref().unwrap();
        assert!(why.starts_with("127.0.0.1:465: network error, after the message went out: \
                                 whether it changed anything is unknown"), "{why}");
        let Line::Run { why, .. } = &read[2] else { panic!() };
        assert!(why.as_deref().unwrap().contains("moved on"), "no error, the general reason");
    }

    #[test]
    fn a_verify_reads_as_its_watch_its_readings_and_its_verdict() {
        let read = read(&[
            entry(1, "verify", json!({ "verify": "v_1", "run": "r_3",
                "monitor": "kuma:monitor/12", "status": "waiting", "readings": 3 })),
            entry(2, "verify", json!({ "verify": "v_1", "run": "r_3",
                "monitor": "kuma:monitor/12", "reading": 1, "of": 3, "status": "up" })),
            entry(3, "verify", json!({ "verify": "v_1", "run": "r_3",
                "monitor": "kuma:monitor/12", "reading": 2, "of": 3, "status": "unreadable",
                "why": "timed out" })),
            entry(4, "verify", json!({ "verify": "v_1", "run": "r_3",
                "monitor": "kuma:monitor/12", "status": "held", "readings": [] })),
            entry(5, "verify", json!({ "run": "r_4", "status": "unverified",
                "why": "the case has no monitor of kuma" })),
        ]);
        assert_eq!(
            read,
            [
                note("v_1 watches kuma:monitor/12 after r_3: 3 readings", Tone::Quiet),
                note("v_1 reading 1 of 3: up", Tone::Good),
                note("v_1 reading 2 of 3: unreadable (timed out)", Tone::Quiet),
                note("v_1 held: every reading of kuma:monitor/12 was up", Tone::Good),
                note("r_4 unverified: the case has no monitor of kuma", Tone::Quiet),
            ]
        );
    }

    #[test]
    fn evidence_shows_the_read_its_command_and_the_first_lines_of_its_output() {
        let long: Vec<String> = (0..OUTPUT_LINES + 5).map(|n| format!("line {n}")).collect();
        let read = read(&[
            entry(1, "evidence", json!({ "read": "free", "command": "ssh web-1 free -m",
                "output": "Mem: 512\n", "clipped": false, "failed": false })),
            entry(2, "evidence", json!({ "read": "docker-logs", "command": "docker logs api",
                "output": long.join("\n"), "clipped": false, "failed": true })),
            entry(3, "evidence", json!({ "read": "df", "command": "df", "output": "/ 91%",
                "clipped": true, "failed": false })),
        ]);
        let Line::Evidence { read: id, command, output, cut, failed } = &read[0] else {
            panic!("{read:?}");
        };
        assert_eq!((id.as_str(), command.as_str()), ("free", "ssh web-1 free -m"));
        assert_eq!((output.as_str(), *cut, *failed), ("Mem: 512", false, false));
        let Line::Evidence { output, cut, failed, .. } = &read[1] else { panic!() };
        assert_eq!(output.lines().count(), OUTPUT_LINES);
        assert!(*cut && *failed);
        // The host cut it before it was stored.
        assert!(matches!(&read[2], Line::Evidence { cut: true, .. }));
    }

    #[test]
    fn a_message_id_is_fresh_each_time_and_fits_the_host() {
        let (a, b) = (client_id(), client_id());
        assert_ne!(a, b);
        assert!(a.len() <= 100 && a.bytes().all(|b| b.is_ascii_graphic() && b != b'/'));
    }
}
