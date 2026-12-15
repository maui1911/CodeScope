//! A bot's memory on its page, the Memory tab: the facts of each memory file with where each came
//! from, the changes a tainted case left waiting with Accept and Reject, and the commits that
//! changed memory with Undo. See `docs/bots/README.md` §5.7 and `host-api.md` §3.

use std::sync::Arc;

use codescope_bots_proto::api::{
    MemoryCommit, MemoryFact, MemoryFile, MemoryHistory, MemoryView, PendingChange, PendingResult,
};
use codescope_core::Theme;
use codescope_core::bot_hosts::{self, HostError};
use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, AppContext as _, Context, Hsla, InteractiveElement, IntoElement, MouseButton,
    MouseDownEvent, ParentElement, SharedString, Styled, div, px,
};

use crate::app::AppShell;
use crate::bot_page::BotPage;
use crate::bot_view::button;
use crate::bots::{LiveHost, clip, now_secs};
use crate::control_room::{age, chip, column, label, quiet_line};
use crate::theme;

const VERSION: &str = env!("CARGO_PKG_VERSION");

/// The most lines of `MEMORY.md` a wake loads.
const LOADED_LINES: usize = 200;
/// The most diff lines a commit shows.
const DIFF_SHOWN: usize = 8;
/// The longest note.
const NOTE_MAX: usize = 300;
/// The most changes the host settles in one request.
const SETTLE_BATCH: usize = 50;

/// The Memory tab's state on a bot's page.
#[derive(Default)]
pub(crate) struct MemoryPage {
    /// The memory files and what waits; `None` until read.
    pub view: Option<MemoryView>,
    /// The commits that changed memory, newest first; `None` until read.
    pub history: Option<Vec<MemoryCommit>>,
    /// Why the last read failed.
    pub error: Option<String>,
    /// What the last accept, reject or undo came to, and whether it went wrong.
    pub note: Option<(String, bool)>,
    /// An accept, reject or undo is on its way.
    pub busy: bool,
    reading: bool,
    read_again: bool,
}

/// When and from where a fact came, as its line shows it.
pub(crate) fn fact_source(fact: &MemoryFact) -> String {
    let from = match fact.source.as_deref() {
        None | Some("owner") => "yours".to_string(),
        Some(source) => format!("from {source}"),
    };
    match &fact.date {
        Some(date) => format!("{date} · {from}"),
        None => from,
    }
}

/// A memory file's heading.
pub(crate) fn file_title(file: &MemoryFile) -> String {
    match file.file.as_str() {
        "MEMORY.md" => format!("MEMORY.md · {} of {LOADED_LINES} lines", file.lines),
        "memory/archive.md" => "RETIRED · memory/archive.md".to_string(),
        other => format!("{other} · {} lines", file.lines),
    }
}

/// A change waiting for the owner: what it does, and where it came from.
pub(crate) fn pending_lines(change: &PendingChange, now: f64) -> (String, String) {
    let verb = if change.change == "forget" { "Forget" } else { "Remember" };
    let ago = match age(&change.at, now).as_str() {
        "" => String::new(),
        "now" => " · just now".to_string(),
        ago => format!(" · {ago} ago"),
    };
    let what = format!("{verb}: {}", change.fact);
    let from = format!("{} in {} · {}{ago}", change.id, change.file, change.case);
    (what, from)
}

/// A commit of the history as its row shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CommitRow {
    pub title: String,
    pub meta: String,
    /// The commit that undid it, short.
    pub undone_by: Option<String>,
    /// Whether Undo is offered: the host can revert it, it changed lines, and nothing undid it
    /// yet.
    pub undoable: bool,
}

fn short(commit: &str) -> String {
    commit.chars().take(8).collect()
}

/// `commit`'s row; `device` is this device's id on the host, so its own moves read *by you*.
pub(crate) fn commit_row(commit: &MemoryCommit, now: f64, device: &str) -> CommitRow {
    let title = commit
        .subject
        .split_once("): ")
        .map_or(commit.subject.as_str(), |(_, rest)| rest);
    let mut meta = vec![commit.author.clone()];
    meta.extend(commit.case.clone());
    if let Some(by) = &commit.by {
        let did = if commit.reverts.is_some() { "undone" } else { "accepted" };
        meta.push(match by.strip_prefix("codescope:") {
            Some(id) if id == device => format!("{did} by you"),
            Some(id) => format!("{did} on {id}"),
            None if by.starts_with("phone:") => format!("{did} on your phone"),
            None => format!("{did} by {by}"),
        });
    }
    match age(&commit.at, now).as_str() {
        "" => {}
        "now" => meta.push("just now".to_string()),
        ago => meta.push(format!("{ago} ago")),
    }
    meta.push(short(&commit.commit));
    CommitRow {
        title: clip(title, 120),
        meta: meta.join(" · "),
        undone_by: commit.reverted_by.as_deref().map(short),
        undoable: commit.revertible && commit.reverted_by.is_none() && !commit.diff.is_empty(),
    }
}

/// What an accept or reject came to, and whether any of it went wrong.
pub(crate) fn settled_note(accept: bool, results: &[PendingResult]) -> (String, bool) {
    let count = |outcome: &str| results.iter().filter(|r| r.outcome == outcome).count();
    let mut said = Vec::new();
    let done = count("committed") + count("unchanged") + count("rejected");
    if done > 0 {
        let verb = if accept { "Accepted" } else { "Rejected" };
        said.push(format!("{verb} {done}."));
    }
    let gone = count("gone");
    if gone > 0 {
        said.push(format!("{gone} no longer waited."));
    }
    let refused: Vec<&PendingResult> = results.iter().filter(|r| r.outcome == "refused").collect();
    for result in &refused {
        let why = result.why.as_deref().unwrap_or("memory refused it");
        said.push(format!("{} still waits: {why}.", result.id));
    }
    (clip(&said.join(" "), NOTE_MAX), !refused.is_empty())
}

/// A diff line as the history shows it: a fact's `- ` after the sign goes, `+- x` reads `+ x`.
pub(crate) fn diff_shown(line: &str) -> String {
    let mut chars = line.chars();
    match chars.next() {
        Some(sign @ ('+' | '-')) => {
            let rest = chars.as_str();
            format!("{sign} {}", rest.strip_prefix("- ").unwrap_or(rest))
        }
        _ => line.to_string(),
    }
}

fn diff_color(line: &str, theme: &Arc<Theme>) -> Hsla {
    match line.chars().next() {
        Some('+') => theme::signal_ok(),
        Some('-') => theme::danger(),
        _ => theme::ink_dim(theme),
    }
}

impl AppShell {
    /// Read the bot's memory and its history; one read at a time.
    pub(crate) fn read_bot_memory(&mut self, cx: &mut Context<Self>) {
        let Some(host) = self.bot_page_host().map(|live| live.host.clone()) else {
            return;
        };
        let Some(page) = self.bot_page.as_mut() else {
            return;
        };
        let memory = &mut page.memory;
        if memory.reading {
            memory.read_again = true;
            return;
        }
        memory.reading = true;
        let (generation, bot) = (page.generation, page.bot.clone());
        cx.spawn(async move |this, cx| {
            let read = cx
                .background_spawn(async move {
                    let view = bot_hosts::memory(&host, VERSION, &bot)?;
                    let history = bot_hosts::memory_history(&host, VERSION, &bot)?;
                    Ok::<_, HostError>((view, history))
                })
                .await;
            let _ = this.update(cx, |this, cx| this.take_bot_memory(generation, read, cx));
        })
        .detach();
    }

    fn take_bot_memory(
        &mut self,
        generation: u64,
        read: Result<(MemoryView, MemoryHistory), HostError>,
        cx: &mut Context<Self>,
    ) {
        let page = self.bot_page.as_mut();
        let Some(page) = page.filter(|page| page.generation == generation) else {
            return;
        };
        let memory = &mut page.memory;
        memory.reading = false;
        match read {
            Ok((view, history)) => {
                memory.view = Some(view);
                memory.history = Some(history.commits);
                memory.error = None;
            }
            Err(why) => memory.error = Some(clip(&why.to_string(), NOTE_MAX)),
        }
        if std::mem::take(&mut memory.read_again) {
            self.read_bot_memory(cx);
        }
        cx.notify();
    }

    /// Accept (`accept`) or reject the waiting changes `pending`.
    pub(crate) fn settle_bot_memory(
        &mut self,
        pending: Vec<String>,
        accept: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(host) = self.bot_page_host().map(|live| live.host.clone()) else {
            return;
        };
        let Some(page) = self.bot_page.as_mut() else {
            return;
        };
        if page.memory.busy || pending.is_empty() {
            return;
        }
        page.memory.busy = true;
        page.memory.note = None;
        let (generation, bot) = (page.generation, page.bot.clone());
        cx.spawn(async move |this, cx| {
            let settled = cx
                .background_spawn(async move {
                    let mut results = Vec::new();
                    for batch in pending.chunks(SETTLE_BATCH) {
                        match bot_hosts::settle_memory(&host, VERSION, &bot, batch, accept) {
                            Ok(settled) => results.extend(settled),
                            Err(why) => return (results, Some(why)),
                        }
                    }
                    (results, None)
                })
                .await;
            let (results, failed) = settled;
            let (mut text, mut bad) = settled_note(accept, &results);
            if let Some(why) = failed {
                text = clip(format!("{text} {why}").trim(), NOTE_MAX);
                bad = true;
            }
            let note = (text, bad);
            let _ = this.update(cx, |this, cx| this.bot_memory_done(generation, note, cx));
        })
        .detach();
        cx.notify();
    }

    /// Undo memory commit `commit`.
    pub(crate) fn revert_bot_memory(&mut self, commit: String, cx: &mut Context<Self>) {
        let Some(host) = self.bot_page_host().map(|live| live.host.clone()) else {
            return;
        };
        let Some(page) = self.bot_page.as_mut() else {
            return;
        };
        if page.memory.busy {
            return;
        }
        page.memory.busy = true;
        page.memory.note = None;
        let (generation, bot) = (page.generation, page.bot.clone());
        cx.spawn(async move |this, cx| {
            let reverted = cx
                .background_spawn(async move {
                    bot_hosts::revert_memory(&host, VERSION, &bot, &commit)
                })
                .await;
            let note = match reverted {
                Ok(Some(done)) => (format!("Undone, as commit {}.", short(&done)), false),
                Ok(None) => ("That commit was undone already.".to_string(), false),
                Err(why) => (clip(&why.to_string(), NOTE_MAX), true),
            };
            let _ = this.update(cx, |this, cx| this.bot_memory_done(generation, note, cx));
        })
        .detach();
        cx.notify();
    }

    fn bot_memory_done(&mut self, generation: u64, note: (String, bool), cx: &mut Context<Self>) {
        let page = self.bot_page.as_mut();
        let Some(page) = page.filter(|page| page.generation == generation) else {
            return;
        };
        page.memory.busy = false;
        page.memory.note = Some(note);
        self.read_bot_memory(cx);
        cx.notify();
    }

    /// The Memory tab.
    pub(crate) fn bot_memory(
        &self,
        page: &BotPage,
        live: &LiveHost,
        theme: &Arc<Theme>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let memory = &page.memory;
        let can_change = live.can_approve();
        let mut facts = column("bot-memory-facts", theme).flex_grow();
        if let Some(why) = &memory.error {
            let said = format!("The memory can't be read: {why}");
            facts = facts.child(quiet_line(said, theme::danger()));
        }
        if let Some((note, bad)) = &memory.note {
            let color = if *bad { theme::danger() } else { theme::signal_ok() };
            facts = facts.child(quiet_line(note.clone(), color));
        }
        if !can_change {
            let said = "This device was paired without approve: it can read the memory, not \
                        change it.";
            facts = facts.child(quiet_line(said, theme::ink_dim(theme)));
        }
        let Some(view) = &memory.view else {
            let said = if memory.error.is_some() { "" } else { "Reading…" };
            return facts.child(quiet_line(said, theme::ink_dim(theme))).into_any_element();
        };
        if !view.pending.is_empty() {
            facts = facts.child(self.memory_waiting(view, can_change, memory.busy, theme, cx));
        }
        for file in &view.files {
            facts = facts.child(memory_file(file, theme));
        }
        if view.files.is_empty() {
            facts = facts.child(quiet_line("It remembers nothing yet.", theme::ink_dim(theme)));
        }
        let mut history = column("bot-memory-history", theme).w(px(440.0)).flex_shrink_0();
        match memory.history.as_deref() {
            None => history = history.child(quiet_line("Reading…", theme::ink_dim(theme))),
            Some(commits) => {
                history = history.child(label("HISTORY", Some(commits.len())));
                let now = now_secs();
                for commit in commits {
                    let row = commit_row(commit, now, &page.device);
                    let undo = can_change && row.undoable;
                    let busy = memory.busy;
                    history = history.child(self.memory_commit(commit, row, undo, busy, theme, cx));
                }
            }
        }
        let mut body = div().flex().flex_row().flex_grow().child(facts).child(history);
        body.style().min_size.height = Some(gpui::Length::Definite(px(0.0).into()));
        body.into_any_element()
    }

    fn memory_waiting(
        &self,
        view: &MemoryView,
        can_change: bool,
        busy: bool,
        theme: &Arc<Theme>,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let now = now_secs();
        let all: Vec<String> = view.pending.iter().map(|change| change.id.clone()).collect();
        // `key` is a change's id, or `all`.
        let settle = |key: &str, ids: Vec<String>, accept: bool, cx: &mut Context<Self>| {
            let verb = if accept { "Accept" } else { "Reject" };
            let id = format!("bot-memory-{}-{key}", verb.to_lowercase());
            let text = if key == "all" { format!("{verb} all") } else { verb.to_string() };
            button(id, text, theme).when(busy, |s| s.opacity(0.45)).on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                    if event.click_count == 1 {
                        this.settle_bot_memory(ids.clone(), accept, cx);
                    }
                }),
            )
        };
        let mut head = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .child(label("WAITING FOR YOU", Some(view.pending.len())).pb(px(0.0)));
        if can_change && view.pending.len() > 1 {
            head = head
                .child(settle("all", all.clone(), true, cx))
                .child(settle("all", all, false, cx));
        }
        let mut block = div()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .pb(px(8.0))
            .child(head)
            .child(quiet_line(
                "A case with outside text taught these; none counts until you accept it.",
                theme::ink_dim(theme),
            ));
        for change in &view.pending {
            let (what, from) = pending_lines(change, now);
            let tag = if change.change == "forget" { "FORGET" } else { "REMEMBER" };
            let mut card = div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(10.0))
                .p(px(10.0))
                .rounded(px(6.0))
                .border_1()
                .border_color(theme::signal_warn())
                .child(chip(tag, theme::signal_warn()))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_grow()
                        .min_w(px(0.0))
                        .gap(px(2.0))
                        .child(quiet_line(what, theme::ink(theme)))
                        .child(meta_line(from)),
                );
            if can_change {
                let one = vec![change.id.clone()];
                card = card
                    .child(settle(&change.id, one.clone(), true, cx))
                    .child(settle(&change.id, one, false, cx));
            }
            block = block.child(card);
        }
        block
    }

    fn memory_commit(
        &self,
        commit: &MemoryCommit,
        row: CommitRow,
        undo: bool,
        busy: bool,
        theme: &Arc<Theme>,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let mut head = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .child(
                div().flex_grow().min_w(px(0.0)).child(quiet_line(row.title, theme::ink(theme))),
            );
        if let Some(by) = &row.undone_by {
            head = head.child(meta_line(format!("undone by {by}")));
        } else if undo {
            let target = commit.commit.clone();
            let id = SharedString::from(format!("bot-memory-undo-{}", short(&target)));
            let undo = button(id, "Undo", theme).when(busy, |s| s.opacity(0.45)).on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                    if event.click_count == 1 {
                        this.revert_bot_memory(target.clone(), cx);
                    }
                }),
            );
            head = head.child(undo);
        }
        let mut card = div()
            .flex()
            .flex_col()
            .gap(px(3.0))
            .pb(px(10.0))
            .border_b_1()
            .border_color(theme::divider(theme))
            .when(row.undone_by.is_some(), |s| s.opacity(0.6))
            .child(head)
            .child(meta_line(row.meta));
        for line in commit.diff.iter().take(DIFF_SHOWN) {
            card = card.child(
                div()
                    .text_size(px(11.0))
                    .font(theme::font_mono())
                    .text_color(diff_color(line, theme))
                    .child(SharedString::from(clip(&diff_shown(line), 200))),
            );
        }
        if commit.diff.len() > DIFF_SHOWN {
            card = card.child(meta_line(format!("{} more lines", commit.diff.len() - DIFF_SHOWN)));
        }
        card
    }
}

fn meta_line(text: impl Into<SharedString>) -> gpui::Div {
    div()
        .text_size(px(10.5))
        .font(theme::font_mono())
        .text_color(theme::text_faint())
        .child(text.into())
}

fn memory_file(file: &MemoryFile, theme: &Arc<Theme>) -> gpui::Div {
    let mut block = div()
        .flex()
        .flex_col()
        .gap(px(6.0))
        .pb(px(8.0))
        .child(label(file_title(file), None));
    if file.facts.is_empty() {
        block = block.child(quiet_line("No facts.", theme::ink_dim(theme)));
    }
    for fact in &file.facts {
        block = block.child(
            div()
                .flex()
                .flex_col()
                .gap(px(1.0))
                .child(quiet_line(fact.text.clone(), theme::ink(theme)))
                .child(meta_line(fact_source(fact))),
        );
    }
    block
}

/// The Memory tab's label: its waiting changes counted.
pub(crate) fn tab_title(page: &BotPage) -> String {
    match page.memory.view.as_ref().map(|view| view.pending.len()) {
        Some(waiting) if waiting > 0 => format!("Memory {waiting}"),
        _ => "Memory".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fact(date: Option<&str>, source: Option<&str>) -> MemoryFact {
        MemoryFact {
            text: "api runs on web-1".into(),
            date: date.map(str::to_string),
            source: source.map(str::to_string),
        }
    }

    #[test]
    fn a_fact_reads_as_its_day_and_whose_it_is() {
        assert_eq!(fact_source(&fact(Some("2026-11-02"), Some("owner"))), "2026-11-02 · yours");
        assert_eq!(fact_source(&fact(Some("2026-12-01"), Some("c_41"))), "2026-12-01 · from c_41");
        assert_eq!(fact_source(&fact(None, None)), "yours", "a bare line is the owner's");
        let file = |name: &str| MemoryFile { file: name.into(), facts: vec![], lines: 12 };
        assert_eq!(file_title(&file("MEMORY.md")), "MEMORY.md · 12 of 200 lines");
        assert_eq!(file_title(&file("memory/api.md")), "memory/api.md · 12 lines");
        assert_eq!(file_title(&file("memory/archive.md")), "RETIRED · memory/archive.md");
    }

    #[test]
    fn a_waiting_change_reads_as_what_it_does_and_where_it_came_from() {
        let change = PendingChange {
            id: "m_3".into(),
            change: "forget".into(),
            file: "MEMORY.md".into(),
            fact: "web-3 serves the old portal".into(),
            case: "c_9".into(),
            wake: "w_12".into(),
            at: "2026-12-12T10:00:00Z".into(),
        };
        let now = codescope_core::time::parse_iso8601_secs("2026-12-12T12:00:00Z").unwrap();
        let (what, from) = pending_lines(&change, now);
        assert_eq!(what, "Forget: web-3 serves the old portal");
        assert_eq!(from, "m_3 in MEMORY.md · c_9 · 2 h ago");
    }

    fn commit(subject: &str) -> MemoryCommit {
        MemoryCommit {
            commit: "0123456789abcdef".into(),
            at: "2026-12-12T10:00:00Z".into(),
            author: "Sentinel".into(),
            subject: subject.into(),
            case: Some("c_9".into()),
            wake: Some("w_12".into()),
            by: Some("codescope:d_2".into()),
            reverts: None,
            reverted_by: None,
            revertible: true,
            diff: vec!["+- the portal is slow · 2026-12-12 · from: c_9".into()],
        }
    }

    #[test]
    fn a_commit_reads_as_what_it_did_who_let_it_and_whether_it_can_be_undone() {
        let now = codescope_core::time::parse_iso8601_secs("2026-12-12T10:00:30Z").unwrap();
        let row = commit_row(&commit("memory(sentinel): remember in MEMORY.md"), now, "d_1");
        assert_eq!(row.title, "remember in MEMORY.md");
        assert_eq!(row.meta, "Sentinel · c_9 · accepted on d_2 · just now · 01234567");
        let mine = commit_row(&commit("x"), now, "d_2");
        assert_eq!(mine.meta, "Sentinel · c_9 · accepted by you · just now · 01234567");
        assert!(row.undoable && row.undone_by.is_none());

        let undone = MemoryCommit { reverted_by: Some("fedcba9876".into()), ..commit("x") };
        let row = commit_row(&undone, now, "d_1");
        assert_eq!((row.undoable, row.undone_by.as_deref()), (false, Some("fedcba98")));

        let revert = MemoryCommit {
            author: "Owner".into(),
            case: None,
            reverts: Some("abc".into()),
            ..commit("memory(sentinel): revert 0123456789ab")
        };
        let row = commit_row(&revert, now, "d_2");
        assert_eq!(row.meta, "Owner · undone by you · just now · 01234567");
        assert!(row.undoable, "an undo can be undone");
        let empty = MemoryCommit { diff: vec![], ..commit("x") };
        assert!(!commit_row(&empty, now, "d_1").undoable, "nothing to undo");
        let first = MemoryCommit { revertible: false, ..commit("bots") };
        assert!(!commit_row(&first, now, "d_1").undoable, "the host can't revert it");
        assert_eq!(diff_shown("+- api runs on web-1"), "+ api runs on web-1");
        assert_eq!(diff_shown("-- gone"), "- gone");
        assert_eq!(diff_shown("+# Sentinel"), "+ # Sentinel");
    }

    #[test]
    fn an_accept_says_what_landed_and_what_still_waits() {
        let result = |id: &str, outcome: &str, why: Option<&str>| PendingResult {
            id: id.into(),
            outcome: outcome.into(),
            commit: None,
            why: why.map(str::to_string),
        };
        let results = [
            result("m_1", "committed", None),
            result("m_2", "unchanged", None),
            result("m_3", "refused", Some("MEMORY.md has no fact that reads \"x\"")),
            result("m_4", "gone", None),
        ];
        let (note, bad) = settled_note(true, &results);
        let still = "m_3 still waits: MEMORY.md has no fact that reads \"x\".";
        assert_eq!(note, format!("Accepted 2. 1 no longer waited. {still}"));
        assert!(bad);
        let (note, bad) = settled_note(false, &[result("m_1", "rejected", None)]);
        assert_eq!((note.as_str(), bad), ("Rejected 1.", false));
    }
}
