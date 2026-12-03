//! Board panel: the boards in `settings.json` and what dispatch does with their items
//! (ADR-0027). It takes the work-area slot the Overview, the Bots inbox and the diff viewer
//! share; opening one closes the others. Boards are read every 30 s whether or not the panel is
//! on stage.

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use codescope_core::board::error_log::{BoardError, ReadChange, read_change};
use codescope_core::board::github::{LINKED_PULL_REQUEST_WORKFLOW, moves_back_from_review};
use codescope_core::board::host::{Host, TriggerReads};
use codescope_core::board::turn::OpenPullRequest;
use codescope_core::board::{
    Board, BoardItem, BoardRef, BoardSettings, ColumnRole, ItemKind, ItemState, PanelColumn,
    PanelGroup, PanelSection, RoleKind, effective_mapping, missing_roles, panel_columns,
};
use codescope_core::{Settings, Theme};
use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, AppContext as _, Context, Hsla, InteractiveElement, IntoElement, MouseButton,
    ParentElement, Render, SharedString, StatefulInteractiveElement, Styled, Window, div, px,
};

use crate::app::AppShell;
use crate::app::board_dispatch::{
    CardNote, DispatchCount, DispatchState, DrawerRead, NoteTone, ReadInput, ReadOutput,
    TurnLabel, read_boards,
};
use crate::dialogs::confirm::ConfirmSpec;
use crate::guide::{CardState, learn_more};
use crate::theme;

pub(crate) const BOARD_READ_INTERVAL: Duration = Duration::from_secs(30);
const MOVE_BACK_SHOWN_WITHIN: Duration = Duration::from_secs(60);
const READ_AGE_REFRESH: Duration = Duration::from_secs(5);
const DONE_PREVIEW: usize = 5;
/// GitHub's colour for a merged pull request or a completed issue.
const DONE_PURPLE: u32 = 0xbc3fbc;

#[derive(Default)]
pub(crate) struct BoardPanelState {
    pub reads_by_url: HashMap<String, BoardRead>,
    pub selected_url: Option<String>,
    pub show_all_done: bool,
    pub filter: BoardFilter,
    /// The item whose drawer is open, on the selected board.
    pub drawer: Option<String>,
    /// What the open drawer read of its item.
    pub details: Option<DrawerRead>,
    /// Items CodeScope moved back to Todo for the user, until a read shows the move.
    pub moved_back: HashMap<String, MoveBack>,
    pub reading: bool,
    pub last_read: Option<Instant>,
    pub dispatch: DispatchState,
}

/// Which items of the selected board the panel shows.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum BoardFilter {
    /// The user's own items, as [`AppShell::my_items`] has them.
    Mine,
    #[default]
    All,
    /// The items that need the user, as the board header counts them.
    NeedsYou,
}

/// What the cards of a board show beyond their item, by item id.
struct Cards<'a> {
    notes: &'a HashMap<String, CardNote>,
    turns: &'a HashMap<String, TurnLabel>,
    /// The item whose drawer is open.
    selected: Option<&'a str>,
    /// Who moves items to Done on the board's host.
    done_by: &'static str,
}

/// The board's host as a sentence names it; GitHub for a board CodeScope can't place.
fn host_name(settings: &BoardSettings) -> &'static str {
    Host::of(settings).map_or("GitHub", |host| host.name())
}

/// Who moves an item to Done on the board: GitHub's workflows do, on Gitea a person does.
fn done_by(settings: &BoardSettings) -> &'static str {
    match Host::of(settings) {
        Some(Host::Gitea(_)) => "you move items here",
        _ => "moved by GitHub",
    }
}

/// A move back to Todo the panel already shows, before a board read does.
pub(crate) struct MoveBack {
    /// The Todo column's option id.
    pub column: String,
    /// The item's column and when it was set there, as the panel had them before the move.
    pub from: (Option<String>, Option<String>),
    /// When the user moved it, and once GitHub took the move, when it did.
    pub at: Instant,
    /// Set until GitHub answers the move.
    pub pending: bool,
}

#[derive(Default)]
pub(crate) struct BoardRead {
    pub last_good: Option<Board>,
    pub error: Option<String>,
    /// When `last_good` was read.
    pub read_at: Option<Instant>,
    /// Last moves and linked pull requests of the items in trigger columns; `None` until read.
    pub triggers: Option<TriggerReads>,
    /// The open pull request of each item in *In progress* or *In review*, by content id, as the
    /// last read that could read them found it.
    pub turns: Option<HashMap<String, Option<OpenPullRequest>>>,
    pub workflows: Option<Vec<String>>,
    pub workflows_read_at: Option<Instant>,
}

/// What `board.log` says of a change in a board's read, and the message.
fn read_line(change: ReadChange<'_>) -> (&'static str, String) {
    match change {
        ReadChange::Failing(message) => ("Couldn't read the board", message.to_string()),
        ReadChange::ReadsAgain => ("Reads the board again", String::new()),
    }
}

pub(crate) fn read_age(read_at: Option<Instant>) -> SharedString {
    let Some(at) = read_at else {
        return "not read yet".into();
    };
    let secs = at.elapsed().as_secs();
    match secs {
        0..5 => "read just now".into(),
        5..60 => format!("read {} s ago", secs / 5 * 5).into(),
        _ => format!("read {} min ago", secs / 60).into(),
    }
}

/// Keeps an item CodeScope moved back to Todo in Todo while the read still has it where it was
/// before the move, as a read can be older than the move. A read that shows the move, or a later
/// one, is taken as it is, and so is the item's old place once the move has had
/// [`MOVE_BACK_SHOWN_WITHIN`] to show.
fn keep_moves_back(board: &mut Board, moved_back: &mut HashMap<String, MoveBack>, now: Instant) {
    moved_back.retain(|item_id, back| {
        let waiting =
            back.pending || now.saturating_duration_since(back.at) < MOVE_BACK_SHOWN_WITHIN;
        let Some(item) = board.items.iter_mut().find(|item| item.id == *item_id) else {
            return waiting;
        };
        let as_before = (&item.column_id, &item.column_set_at) == (&back.from.0, &back.from.1);
        if !(as_before && waiting) {
            return false;
        }
        item.column_id = Some(back.column.clone());
        true
    });
}

pub(crate) fn board_label(settings: &BoardSettings, read: Option<&BoardRead>) -> SharedString {
    if let Some(board) = read.and_then(|r| r.last_good.as_ref()) {
        return board.title.clone().into();
    }
    match BoardRef::parse_url(&settings.url) {
        Some(board) => format!("{}/{}", board.owner, board.number).into(),
        None => settings.url.clone().into(),
    }
}

fn who_moves(role: Option<ColumnRole>, has_column: bool, done_by: &'static str) -> &'static str {
    match role.map(ColumnRole::kind) {
        Some(RoleKind::Trigger) => "you move items here",
        Some(RoleKind::Progress) => "CodeScope moves items here",
        Some(RoleKind::Rest) => "nothing runs",
        Some(RoleKind::Host) => done_by,
        None if has_column => "no role",
        None => "",
    }
}

fn state_color(item: &BoardItem, theme: &Theme) -> Hsla {
    kind_color(item.kind, item.state, theme)
}

/// The purple GitHub gives what is merged or done.
pub(crate) fn done_purple() -> Hsla {
    theme::rgb_to_hsla(codescope_core::Rgb::from_hex(DONE_PURPLE))
}

fn kind_color(kind: ItemKind, state: ItemState, theme: &Theme) -> Hsla {
    match (kind, state) {
        (ItemKind::Draft, _) => theme::text_faint(),
        (_, ItemState::Merged) | (ItemKind::Issue, ItemState::Closed) => done_purple(),
        (ItemKind::PullRequest, ItemState::Closed) => theme::danger(),
        (ItemKind::PullRequest, ItemState::Open) => theme::accent(theme),
        (ItemKind::Issue, ItemState::Open) => theme::signal_ok(),
    }
}

fn item_reference(item: &BoardItem) -> SharedString {
    let repo = item
        .repository
        .as_deref()
        .map(|r| r.rsplit('/').next().unwrap_or(r))
        .unwrap_or_default();
    match (item.kind, item.number) {
        (ItemKind::Draft, _) | (_, None) => "draft".into(),
        (ItemKind::PullRequest, Some(n)) => format!("PR #{n} · {repo}").into(),
        (ItemKind::Issue, Some(n)) => format!("#{n} · {repo}").into(),
    }
}

impl AppShell {
    pub(crate) fn start_board_poll(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        cx.spawn_in(window, async move |this, cx| {
            loop {
                let Ok(due) = this.update_in(cx, |this, window, cx| {
                    if this.show_board {
                        cx.notify();
                    }
                    this.stamp_board_added_at(cx);
                    this.run_dispatch(window, cx);
                    this.collect_findings(cx);
                    this.watch_pull_requests(cx);
                    this.watch_attention(cx);
                    this.run_handovers(window, cx);
                    this.run_cleanups(window, cx);
                    this.push_board_needs_you(cx);
                    this.begin_board_read(false, cx)
                }) else {
                    break;
                };
                if let Some(input) = due {
                    let output = cx.background_spawn(async move { read_boards(input) }).await;
                    let finished = this.update_in(cx, |this, window, cx| {
                        this.finish_board_read(output, cx);
                        this.run_dispatch(window, cx);
                        this.push_board_needs_you(cx);
                    });
                    if finished.is_err() {
                        break;
                    }
                }
                cx.background_executor().timer(READ_AGE_REFRESH).await;
            }
        })
        .detach();
    }

    fn push_board_needs_you(&self, cx: &mut Context<Self>) {
        let need_you = self.boards_count(cx).map_or(0, |count| count.need_you);
        self.sidebar_entity().update(cx, |sidebar, cx| sidebar.set_board_needs_you(need_you, cx));
    }

    /// Boards without `addedAt`, from before dispatch existed or added by hand to `settings.json`,
    /// count as added now, so earlier moves start nothing.
    fn stamp_board_added_at(&mut self, cx: &mut Context<Self>) {
        if self.settings.boards.iter().all(|b| !b.added_at.is_empty()) {
            return;
        }
        let now = codescope_core::time::now_iso8601();
        let saved = Settings::update(self.paths_ref(), |settings| {
            for board in settings.boards.iter_mut().filter(|b| b.added_at.is_empty()) {
                board.added_at = now.clone();
            }
        });
        match saved {
            Ok(settings) => self.apply_settings(settings, cx),
            Err(err) => {
                eprintln!("warning: couldn't save when boards were added: {err:#}");
                let mut settings = (*self.settings).clone();
                for board in settings.boards.iter_mut().filter(|b| b.added_at.is_empty()) {
                    board.added_at = now.clone();
                }
                self.apply_settings(settings, cx);
            }
        }
    }

    pub(crate) fn refresh_boards(&mut self, cx: &mut Context<Self>) {
        let Some(input) = self.begin_board_read(true, cx) else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let output = cx.background_spawn(async move { read_boards(input) }).await;
            let _ = this.update(cx, |this, cx| this.finish_board_read(output, cx));
        })
        .detach();
    }

    fn begin_board_read(&mut self, now: bool, cx: &App) -> Option<ReadInput> {
        let state = &mut self.board;
        let due = now
            || state
                .last_read
                .is_none_or(|at| at.elapsed() >= BOARD_READ_INTERVAL);
        if state.reading || !due || self.settings.boards.is_empty() {
            return None;
        }
        state.reading = true;
        state.last_read = Some(Instant::now());
        Some(self.board_read_input(cx))
    }

    fn finish_board_read(&mut self, mut output: ReadOutput, cx: &mut Context<Self>) {
        self.accept_dispatch_read(&mut output);
        let state = &mut self.board;
        state.reading = false;
        let mut changes = Vec::new();
        for fetch in output.boards {
            let read = state.reads_by_url.entry(fetch.url.clone()).or_default();
            let now = fetch.board.as_ref().map(|_| ()).map_err(String::as_str);
            if let Some(change) = read_change(read.error.is_some(), now) {
                changes.push((fetch.url, read_line(change)));
            }
            match fetch.board {
                Ok(mut board) => {
                    keep_moves_back(&mut board, &mut state.moved_back, Instant::now());
                    read.last_good = Some(board);
                    read.error = None;
                    read.read_at = Some(Instant::now());
                    read.triggers = fetch.triggers;
                    if let Some(turns) = fetch.turns {
                        read.turns = Some(turns);
                    }
                }
                Err(err) => read.error = Some(err),
            }
            if let Some(workflows) = fetch.workflows {
                if let Ok(workflows) = workflows {
                    read.workflows = Some(workflows);
                }
                read.workflows_read_at = Some(Instant::now());
            }
        }
        let configured: Vec<&str> = self
            .settings
            .boards
            .iter()
            .map(|b| b.url.as_str())
            .collect();
        self.board
            .reads_by_url
            .retain(|url, _| configured.contains(&url.as_str()));
        for (board, (what, message)) in changes {
            self.log_board_error(BoardError {
                board: &board,
                number: None,
                what,
                message: &message,
                log: None,
            });
        }
        if self.show_board {
            cx.notify();
        }
    }

    pub(crate) fn accept_board_read(&mut self, url: String, board: Board) {
        self.board.reads_by_url.insert(
            url.clone(),
            BoardRead {
                last_good: Some(board),
                error: None,
                read_at: Some(Instant::now()),
                triggers: None,
                turns: None,
                workflows: None,
                workflows_read_at: None,
            },
        );
        self.board.selected_url = Some(url);
    }

    pub(crate) fn selected_board(&self) -> Option<&BoardSettings> {
        let boards = &self.settings.boards;
        self.board
            .selected_url
            .as_deref()
            .and_then(|url| boards.iter().find(|b| b.url == url))
            .or_else(|| boards.first())
    }

    pub(crate) fn set_show_board(&mut self, value: bool, cx: &mut Context<Self>) {
        if self.show_board == value {
            return;
        }
        if value {
            self.close_diff_viewer(cx);
            self.set_show_overview(false, cx);
            self.set_show_bots(false, cx);
        }
        self.show_board = value;
        self.sidebar_entity()
            .update(cx, |sidebar, cx| sidebar.set_board_visible(value, cx));
        if value {
            self.refresh_boards(cx);
        }
        cx.notify();
    }

    pub(crate) fn remove_board(
        &mut self,
        url: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let host = self
            .settings_ref()
            .boards
            .iter()
            .find(|b| b.url == url)
            .map_or("GitHub", host_name);
        let spec = ConfirmSpec::destructive(
            "Remove this board?",
            format!("CodeScope stops reading it. Nothing changes on {host}."),
        )
        .with_detail(url.clone())
        .with_confirm_label("Remove");
        let answer = self.open_confirm_dialog(spec, window, cx);
        cx.spawn(async move |this, cx| {
            if !answer.await.unwrap_or(false) {
                return;
            }
            let _ = this.update(cx, |this, cx| {
                let saved = Settings::update(this.paths_ref(), |settings| {
                    settings.boards.retain(|b| b.url != url);
                });
                let settings = match saved {
                    Ok(settings) => settings,
                    Err(err) => {
                        let (what, message) = ("Couldn't remove the board", format!("{err:#}"));
                        this.log_board_error(BoardError {
                            board: &url,
                            number: None,
                            what,
                            message: &message,
                            log: None,
                        });
                        this.push_toast(crate::app::ToastKind::Err, what, Some(message.into()), cx);
                        return;
                    }
                };
                this.board.reads_by_url.remove(&url);
                if this.board.selected_url.as_deref() == Some(url.as_str()) {
                    this.board.selected_url = None;
                }
                this.apply_settings(settings, cx);
            });
        })
        .detach();
    }

    pub(crate) fn render_board_panel(
        &self,
        theme: &Arc<Theme>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let canvas = theme::canvas(theme);
        let ink = theme::ink(theme);
        let Some(settings) = self.selected_board().cloned() else {
            return div()
                .flex()
                .flex_col()
                .flex_grow()
                .size_full()
                .bg(canvas)
                .text_color(ink)
                .child(self.render_board_header(theme, None, None, cx))
                .child(self.render_board_empty(theme, cx))
                .into_any_element();
        };
        let read = self.board.reads_by_url.get(&settings.url);
        let notes = self.card_notes(&settings.url, cx);
        let turns = self.turn_labels(&settings.url);
        let need_you = self.need_you_items(&settings.url, &notes, &turns);
        let count = self.dispatch_count(&settings.url, need_you.len(), &turns, cx);
        let shown = match self.board.filter {
            BoardFilter::Mine => Some(self.my_items(&settings.url, cx)),
            BoardFilter::All => None,
            BoardFilter::NeedsYou => Some(need_you),
        };
        let mut body = div().id("board-body").flex_grow().h_full().overflow_scroll();
        body.style().min_size.height = Some(gpui::Length::Definite(px(0.0).into()));
        body.style().min_size.width = Some(gpui::Length::Definite(px(0.0).into()));
        let body = match read.and_then(|r| r.last_good.as_ref()) {
            Some(board) => {
                let board = match &shown {
                    Some(shown) => Cow::Owned(Board {
                        items: board
                            .items
                            .iter()
                            .filter(|item| shown.contains(&item.id))
                            .cloned()
                            .collect(),
                        ..board.clone()
                    }),
                    None => Cow::Borrowed(board),
                };
                let cards = Cards {
                    notes: &notes,
                    turns: &turns,
                    selected: self.board.drawer.as_deref(),
                    done_by: done_by(&settings),
                };
                body.child(self.render_board_columns(theme, &settings, &board, cards, cx))
            }
            None => body.child(self.render_board_message(theme, read)),
        };
        let drawer = self
            .board
            .drawer
            .as_deref()
            .and_then(|item_id| self.item_drawer(&settings.url, item_id, &notes, cx))
            .map(|drawer| self.render_item_drawer(theme, drawer, cx));
        let stage = div()
            .flex()
            .flex_row()
            .flex_grow()
            .min_w(px(0.0))
            .min_h(px(0.0))
            .child(body)
            .children(drawer);
        let missing = read
            .and_then(|r| r.last_good.as_ref())
            .map(|board| missing_roles(board, &effective_mapping(board, &settings.columns)))
            .unwrap_or_default();
        let moves_back = read
            .and_then(|r| r.workflows.as_deref())
            .is_some_and(moves_back_from_review);

        div()
            .flex()
            .flex_col()
            .flex_grow()
            .size_full()
            .min_w(px(0.0))
            .bg(canvas)
            .text_color(ink)
            .font(theme::font_sans())
            .child(self.render_board_header(theme, Some(&settings), Some(count), cx))
            .when(!missing.is_empty(), |s| {
                s.child(render_missing_roles(theme, &missing, &settings))
            })
            .when(moves_back, |s| s.child(render_workflow_warning(theme)))
            .children(self.dispatch_error().map(|err| render_dispatch_error(theme, err)))
            .child(stage)
            .into_any_element()
    }

    fn render_board_header(
        &self,
        theme: &Arc<Theme>,
        selected: Option<&BoardSettings>,
        count: Option<DispatchCount>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let accent = theme::accent(theme);
        let divider = theme::divider(theme);
        let frost = theme::frost_10(theme);
        let read = selected.and_then(|s| self.board.reads_by_url.get(&s.url));

        let eyebrow = div()
            .px(px(7.0))
            .py(px(3.0))
            .border_1()
            .border_color(accent)
            .rounded(px(3.0))
            .text_size(px(10.0))
            .text_color(accent)
            .font(theme::font_mono())
            .child("BOARD");

        let pills: Vec<_> = self
            .settings
            .boards
            .iter()
            .enumerate()
            .map(|(index, board)| {
                let active = selected.is_some_and(|s| s.url == board.url);
                let url = board.url.clone();
                div()
                    .id(("board-pill", index))
                    .px(px(10.0))
                    .py(px(5.0))
                    .rounded(px(6.0))
                    .border_1()
                    .text_size(px(13.0))
                    .cursor_pointer()
                    .when(active, |s| {
                        s.bg(theme::elevated(theme))
                            .border_color(divider)
                            .text_color(theme::ink(theme))
                    })
                    .when(!active, |s| {
                        s.border_color(gpui::transparent_black())
                            .text_color(theme::ink_dim(theme))
                    })
                    .hover(move |s| s.bg(frost))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            this.board.selected_url = Some(url.clone());
                            this.board.show_all_done = false;
                            this.board.drawer = None;
                            this.board.details = None;
                            cx.notify();
                        }),
                    )
                    .child(board_label(board, self.board.reads_by_url.get(&board.url)))
            })
            .collect();

        let status: Option<(SharedString, Hsla)> =
            read.map(|read| match (&read.last_good, &read.error) {
                (_, Some(err)) => (format!("couldn't read: {err}").into(), theme::danger()),
                (Some(board), None) => {
                    let open = board.items.len();
                    let mut text = match open {
                        1 => "1 item".to_string(),
                        n => format!("{n} items"),
                    };
                    if board.truncated {
                        text.push_str(" · the board has more");
                    }
                    if board.closed {
                        let host = selected.map_or("GitHub", host_name);
                        text.push_str(&format!(" · closed on {host}"));
                    }
                    (text.into(), theme::ink_dim(theme))
                }
                (None, None) => ("reading…".into(), theme::ink_dim(theme)),
            });

        let text_button = move |id: &'static str, label: &'static str, color: Hsla| {
            div()
                .id(id)
                .flex_shrink_0()
                .px(px(10.0))
                .py(px(5.0))
                .rounded(px(4.0))
                .text_size(px(13.0))
                .text_color(color)
                .cursor_pointer()
                .hover(move |s| s.bg(frost))
                .child(label)
        };

        let selected_url = selected.map(|s| s.url.clone());
        let has_read = read.is_some_and(|r| r.last_good.is_some());
        let board_url = read
            .and_then(|r| r.last_good.as_ref())
            .map(|b| b.url.clone())
            .or_else(|| selected.and_then(|s| BoardRef::parse_url(&s.url)).map(|b| b.url()));

        div()
            .flex_shrink_0()
            .min_h(px(56.0))
            .px(px(24.0))
            .py(px(10.0))
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(8.0))
            .border_b_1()
            .border_color(divider)
            .child(eyebrow)
            .children(pills)
            .children(status.map(|(text, color)| {
                div()
                    .ml(px(8.0))
                    .text_size(px(13.0))
                    .text_color(color)
                    .child(text)
            }))
            .children(count.map(|count| {
                div()
                    .text_size(px(13.0))
                    .text_color(if count.need_you > 0 {
                        theme::signal_review()
                    } else {
                        theme::ink_dim(theme)
                    })
                    .child(format!("· {}", count.text()))
            }))
            .when(selected.is_some(), |s| s.child(self.render_filter(theme, cx)))
            .child(div().flex_grow())
            .when(selected.is_some(), |s| {
                s.child(
                    div()
                        .text_size(px(11.0))
                        .text_color(theme::text_faint())
                        .font(theme::font_mono())
                        .child(if self.board.reading {
                            SharedString::from("reading…")
                        } else {
                            read_age(read.and_then(|r| r.read_at))
                        }),
                )
            })
            .child(
                text_button("board-add", "+ Add board", accent).on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, window, cx| this.open_add_board_dialog(window, cx)),
                ),
            )
            .when(has_read, |s| {
                s.child(text_button("board-settings", "Board settings", accent).on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, window, cx| {
                        if let Some(url) = this.selected_board().map(|b| b.url.clone()) {
                            this.open_board_settings_dialog(&url, window, cx);
                        }
                    }),
                ))
            })
            .children(board_url.map(|url| {
                let label = match selected.and_then(Host::of) {
                    Some(Host::Gitea(_)) => "Open on Gitea",
                    _ => "Open on GitHub",
                };
                text_button("board-open", label, accent).on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |_, _, _, _| crate::sidebar::open_url_in_browser(&url)),
                )
            }))
            .children(selected_url.map(|url| {
                text_button("board-remove", "Remove", theme::danger()).on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, window, cx| {
                        this.remove_board(url.clone(), window, cx);
                    }),
                )
            }))
            .child(
                text_button("board-back", "← Back to workspace", accent).on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| this.set_show_board(false, cx)),
                ),
            )
            .into_any_element()
    }

    fn render_filter(&self, theme: &Arc<Theme>, cx: &mut Context<Self>) -> impl IntoElement {
        let option = |id: &'static str, label: &'static str, filter: BoardFilter| {
            let active = self.board.filter == filter;
            div()
                .id(id)
                .px(px(9.0))
                .py(px(3.0))
                .rounded(px(5.0))
                .text_size(px(12.0))
                .cursor_pointer()
                .when(active, |s| {
                    s.bg(theme::elevated(theme)).text_color(theme::ink(theme))
                })
                .when(!active, |s| {
                    s.text_color(theme::ink_dim(theme))
                        .hover(|s| s.text_color(theme::ink(theme)))
                })
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        this.board.filter = filter;
                        cx.notify();
                    }),
                )
                .child(label)
        };
        div()
            .ml(px(8.0))
            .flex()
            .flex_row()
            .p(px(2.0))
            .gap(px(2.0))
            .rounded(px(7.0))
            .border_1()
            .border_color(theme::divider(theme))
            .child(option("board-mine", "Mine", BoardFilter::Mine))
            .child(option("board-all", "All", BoardFilter::All))
            .child(option("board-needs-you", "Needs you", BoardFilter::NeedsYou))
    }

    fn render_board_empty(&self, theme: &Arc<Theme>, cx: &mut Context<Self>) -> AnyElement {
        let accent = theme::accent(theme);
        div()
            .flex_grow()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(12.0))
            .child(
                div()
                    .text_size(px(16.0))
                    .text_color(theme::ink(theme))
                    .child("No board yet"),
            )
            .child(
                div()
                    .max_w(px(460.0))
                    .text_size(px(13.0))
                    .text_color(theme::ink_muted(theme))
                    .text_center()
                    .child(
                        "Add a GitHub Projects board to see its items here. CodeScope reads it \
                         every 30 seconds and starts work on the items you move into Research \
                         or Ready.",
                    ),
            )
            .child(
                div()
                    .id("board-empty-add")
                    .mt(px(4.0))
                    .px(px(14.0))
                    .py(px(8.0))
                    .rounded(px(6.0))
                    .bg(accent)
                    .text_size(px(13.0))
                    .text_color(theme::canvas(theme))
                    .cursor_pointer()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, window, cx| this.open_add_board_dialog(window, cx)),
                    )
                    .child("Add board"),
            )
            .into_any_element()
    }

    fn render_board_message(
        &self,
        theme: &Arc<Theme>,
        read: Option<&BoardRead>,
    ) -> impl IntoElement {
        let (title, detail): (SharedString, SharedString) = match read.and_then(|r| r.error.clone())
        {
            Some(err) => (
                "Couldn't read this board".into(),
                format!("{err}. CodeScope tries again every 30 seconds.").into(),
            ),
            None => ("Reading the board…".into(), "".into()),
        };
        div()
            .p(px(24.0))
            .flex()
            .flex_col()
            .gap(px(6.0))
            .child(
                div()
                    .text_size(px(15.0))
                    .text_color(theme::ink(theme))
                    .child(title),
            )
            .child(
                div()
                    .text_size(px(13.0))
                    .text_color(theme::ink_muted(theme))
                    .child(detail),
            )
    }

    fn render_board_columns(
        &self,
        theme: &Arc<Theme>,
        settings: &BoardSettings,
        board: &Board,
        cards: Cards,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let columns = panel_columns(board, &effective_mapping(board, &settings.columns));
        div()
            .flex()
            .flex_row()
            .items_start()
            .gap(px(16.0))
            .px(px(24.0))
            .py(px(20.0))
            .children(columns.iter().map(|column| {
                match column.group {
                    PanelGroup::Done => self
                        .render_done_column(theme, column, board, cards.done_by, cx)
                        .into_any_element(),
                    _ => render_group_column(theme, column, board, &cards, cx).into_any_element(),
                }
            }))
            .into_any_element()
    }

    fn render_done_column(
        &self,
        theme: &Arc<Theme>,
        column: &PanelColumn,
        board: &Board,
        done_by: &'static str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let items: Vec<usize> = column
            .sections
            .iter()
            .flat_map(|s| s.items.iter().copied())
            .collect();
        let total = items.len();
        let shown = if self.board.show_all_done {
            total
        } else {
            total.min(DONE_PREVIEW)
        };
        let rows: Vec<_> = items[..shown]
            .iter()
            .map(|&index| {
                let item = &board.items[index];
                let item_id = item.id.clone();
                let selected = self.board.drawer.as_deref() == Some(item.id.as_str());
                div()
                    .id(("board-done", index))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .px(px(10.0))
                    .py(px(8.0))
                    .border_1()
                    .border_color(if selected {
                        theme::accent(theme)
                    } else {
                        theme::frost_10(theme)
                    })
                    .rounded(px(8.0))
                    .text_color(theme::ink_muted(theme))
                    .cursor_pointer()
                    .hover(|s| s.border_color(theme::frost_20(theme)))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| this.select_board_item(&item_id, cx)),
                    )
                    .child(state_dot(state_color(item, theme)))
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_size(px(11.0))
                            .text_color(theme::text_faint())
                            .font(theme::font_mono())
                            .child(item.number.map(|n| format!("#{n}")).unwrap_or_default()),
                    )
                    .child(
                        div()
                            .min_w(px(0.0))
                            .text_size(px(12.0))
                            .truncate()
                            .child(item.title.clone()),
                    )
            })
            .collect();
        let toggle = (total > DONE_PREVIEW).then(|| {
            let label: SharedString = if self.board.show_all_done {
                "Show fewer".into()
            } else {
                format!("Show all {total}").into()
            };
            div()
                .id("board-done-toggle")
                .px(px(2.0))
                .py(px(4.0))
                .text_size(px(12.0))
                .text_color(theme::accent(theme))
                .cursor_pointer()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.board.show_all_done = !this.board.show_all_done;
                        cx.notify();
                    }),
                )
                .child(label)
        });
        div()
            .w(px(240.0))
            .flex_shrink_0()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(group_heading(
                theme,
                PanelGroup::Done,
                Some(total),
                done_by,
            ))
            .when(column.sections.is_empty(), |s| s.child(not_on_board()))
            .children(rows)
            .children(toggle)
            .into_any_element()
    }
}

fn group_heading(
    theme: &Arc<Theme>,
    group: PanelGroup,
    count: Option<usize>,
    hint: &'static str,
) -> impl IntoElement {
    div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .px(px(2.0))
        .child(
            div()
                .text_size(px(13.0))
                .text_color(theme::ink(theme))
                .child(group.label()),
        )
        .children(count.map(|n| {
            div()
                .text_size(px(11.0))
                .text_color(theme::text_faint())
                .font(theme::font_mono())
                .child(n.to_string())
        }))
        .child(div().flex_grow())
        .child(
            div()
                .text_size(px(11.0))
                .text_color(theme::text_faint())
                .child(hint),
        )
}

fn not_on_board() -> impl IntoElement {
    div()
        .px(px(2.0))
        .text_size(px(12.0))
        .text_color(theme::text_faint())
        .child("No column for this on the board")
}

fn render_group_column(
    theme: &Arc<Theme>,
    column: &PanelColumn,
    board: &Board,
    cards: &Cards,
    cx: &mut Context<AppShell>,
) -> impl IntoElement {
    let framed = matches!(
        column.group,
        PanelGroup::Research | PanelGroup::Implementation
    );
    let (width, hint) = match column.group {
        PanelGroup::Todo => (260.0, "backlog · nothing runs"),
        PanelGroup::Research => (300.0, "optional phase"),
        PanelGroup::Implementation => (300.0, "ends in a pull request"),
        PanelGroup::Done => (240.0, cards.done_by),
    };
    let count = (!framed).then(|| column.sections.iter().map(|s| s.items.len()).sum());
    let lone_todo = column.group == PanelGroup::Todo;
    div()
        .w(px(width))
        .flex_shrink_0()
        .flex()
        .flex_col()
        .gap(px(10.0))
        .when(framed, |s| {
            s.p(px(12.0))
                .bg(theme::with_alpha(theme.chrome.ink, 0.02))
                .border_1()
                .border_color(theme::frost_10(theme))
                .rounded(px(10.0))
        })
        .child(group_heading(theme, column.group, count, hint))
        .when(column.sections.is_empty(), |s| s.child(not_on_board()))
        .children(column.sections.iter().map(|section| {
            let heading = !(lone_todo && section.role == Some(ColumnRole::Todo));
            render_section(theme, section, board, heading, cards, cx).into_any_element()
        }))
}

fn render_section(
    theme: &Arc<Theme>,
    section: &PanelSection,
    board: &Board,
    heading: bool,
    cards: &Cards,
    cx: &mut Context<AppShell>,
) -> impl IntoElement {
    let trigger = section.role.map(ColumnRole::kind) == Some(RoleKind::Trigger);
    let name: SharedString = section
        .column
        .clone()
        .unwrap_or_else(|| "No status".to_string())
        .into();
    let who = who_moves(section.role, section.column.is_some(), cards.done_by);
    div()
        .flex()
        .flex_col()
        .gap(px(8.0))
        .when(heading, |s| {
            s.child(
                div()
                    .pt(px(4.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .text_size(px(11.0))
                    .font(theme::font_mono())
                    .child(
                        div()
                            .text_color(if trigger {
                                theme::accent(theme)
                            } else {
                                theme::ink_muted(theme)
                            })
                            .child(name),
                    )
                    .child(
                        div()
                            .text_color(theme::text_faint())
                            .child(section.items.len().to_string()),
                    )
                    .child(div().flex_grow())
                    .child(div().text_color(theme::text_faint()).child(who)),
            )
        })
        .children(section.items.iter().map(|&index| {
            let item = &board.items[index];
            let chosen = cards.selected == Some(item.id.as_str());
            let (note, turn) = (cards.notes.get(&item.id), cards.turns.get(&item.id));
            render_card(theme, (item, index, chosen), (note, turn), cx).into_any_element()
        }))
}

fn render_card(
    theme: &Arc<Theme>,
    (item, index, selected): (&BoardItem, usize, bool),
    (dispatch, turn): (Option<&CardNote>, Option<&TurnLabel>),
    cx: &mut Context<AppShell>,
) -> impl IntoElement {
    let note = match item.state {
        ItemState::Closed => Some("closed"),
        ItemState::Merged => Some("merged"),
        ItemState::Open => None,
    };
    let accent = theme::accent(theme);
    let reference = div()
        .id(("board-card-reference", index))
        .when_some(item.url.clone(), |s, url| {
            s.hover(move |s| s.text_color(accent))
                .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                    cx.stop_propagation();
                    crate::sidebar::open_url_in_browser(&url);
                })
        })
        .child(match item.url {
            Some(_) => format!("{} ↗", item_reference(item)).into(),
            None => item_reference(item),
        });
    let item_id = item.id.clone();
    div()
        .id(("board-card", index))
        .flex()
        .flex_col()
        .gap(px(6.0))
        .px(px(12.0))
        .py(px(10.0))
        .bg(theme::elevated(theme))
        .border_1()
        .border_color(if selected {
            accent
        } else {
            theme::divider(theme)
        })
        .rounded(px(8.0))
        .cursor_pointer()
        .hover(move |s| s.border_color(accent))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, _, cx| this.select_board_item(&item_id, cx)),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap_x(px(6.0))
                .gap_y(px(2.0))
                .text_size(px(11.0))
                .text_color(theme::text_faint())
                .font(theme::font_mono())
                .child(state_dot(state_color(item, theme)))
                .child(reference)
                .children(note.map(|n| div().child(format!("· {n}"))))
                .children(turn.map(|turn| {
                    div()
                        .flex_grow()
                        .flex()
                        .justify_end()
                        .text_color(if turn.yours {
                            theme::signal_review()
                        } else {
                            theme::ink_muted(theme)
                        })
                        .child(turn.text.clone())
                })),
        )
        .child(
            div()
                .text_size(px(13.0))
                .text_color(theme::ink(theme))
                .child(item.title.clone()),
        )
        .children(dispatch.map(|note| {
            let color = match note.tone {
                NoteTone::Working => theme::accent(theme),
                NoteTone::Waiting => theme::ink_muted(theme),
                NoteTone::NeedsYou => theme::signal_review(),
                NoteTone::Failed => theme::danger(),
            };
            let line = div()
                .min_w(px(0.0))
                .flex_1()
                .text_size(px(11.0))
                .text_color(color)
                .child(note.text.clone());
            let button = note.action.map(|action| {
                let item_id = item.id.clone();
                div()
                    .id(("board-card-action", index))
                    .flex_shrink_0()
                    .px(px(8.0))
                    .py(px(2.0))
                    .rounded(px(4.0))
                    .bg(theme::signal_review())
                    .text_size(px(11.0))
                    .text_color(theme::canvas(theme))
                    .cursor_pointer()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            this.take_card_action(action, &item_id, window, cx);
                        }),
                    )
                    .child(action.label())
            });
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .child(line)
                .children(button)
                .child(learn_more_mark(theme, index, note.state))
        }))
}

fn learn_more_mark(theme: &Arc<Theme>, index: usize, state: CardState) -> impl IntoElement {
    let url = learn_more(state);
    let accent = theme::accent(theme);
    let tip = LearnMoreTip {
        background: theme::elevated(theme),
        border: theme::divider(theme),
        text: theme::ink(theme),
    };
    div()
        .id(("board-card-guide", index))
        .flex_shrink_0()
        .size(px(14.0))
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .border_1()
        .border_color(theme::frost_20(theme))
        .text_size(px(9.0))
        .text_color(theme::text_faint())
        .cursor_pointer()
        .hover(move |s| s.text_color(accent).border_color(accent))
        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
            cx.stop_propagation();
            crate::sidebar::open_url_in_browser(&url);
        })
        .tooltip(move |_, cx| cx.new(|_| tip).into())
        .child("?")
}

#[derive(Clone, Copy)]
struct LearnMoreTip {
    background: Hsla,
    border: Hsla,
    text: Hsla,
}

impl Render for LearnMoreTip {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .px(px(8.0))
            .py(px(4.0))
            .rounded(px(4.0))
            .bg(self.background)
            .border_1()
            .border_color(self.border)
            .font(theme::font_sans())
            .text_size(px(11.0))
            .text_color(self.text)
            .child("Learn more")
    }
}

/// The dot that shows an item's kind and state, as its card has it.
pub(crate) fn item_dot(kind: ItemKind, state: ItemState, theme: &Theme) -> impl IntoElement {
    state_dot(kind_color(kind, state, theme))
}

fn state_dot(color: Hsla) -> impl IntoElement {
    div().flex_shrink_0().size(px(6.0)).rounded_full().bg(color)
}

fn render_dispatch_error(theme: &Arc<Theme>, error: &str) -> impl IntoElement {
    div()
        .px(px(24.0))
        .py(px(8.0))
        .border_b_1()
        .border_color(theme::divider(theme))
        .text_size(px(12.0))
        .text_color(theme::danger())
        .child(format!(
            "Nothing starts: CodeScope couldn't ask gh who is signed in ({error})."
        ))
}

fn render_workflow_warning(theme: &Arc<Theme>) -> impl IntoElement {
    div()
        .px(px(24.0))
        .py(px(8.0))
        .border_b_1()
        .border_color(theme::divider(theme))
        .text_size(px(12.0))
        .text_color(theme::ink_muted(theme))
        .child(format!(
            "The board's \u{201c}{LINKED_PULL_REQUEST_WORKFLOW}\u{201d} workflow is on. When a \
             pull request gets linked, it can move the item from In review back to In \
             progress, and CodeScope leaves it there. Turn it off under the board's Workflows \
             on GitHub."
        ))
}

fn render_missing_roles(
    theme: &Arc<Theme>,
    missing: &[ColumnRole],
    settings: &BoardSettings,
) -> impl IntoElement {
    let names: Vec<&str> = missing.iter().map(|r| r.label()).collect();
    let add = match Host::of(settings) {
        Some(Host::Gitea(_)) => "Add them as columns of the board on Gitea",
        _ => "Add them as options of the board's Status field on GitHub",
    };
    div()
        .px(px(24.0))
        .py(px(8.0))
        .border_b_1()
        .border_color(theme::divider(theme))
        .text_size(px(12.0))
        .text_color(theme::ink_muted(theme))
        .child(format!(
            "Not on this board: {}. {add}; CodeScope finds them by name.",
            names.join(", ")
        ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn board_with_item_in(column: &str, set_at: &str) -> Board {
        let item = BoardItem {
            id: "PVTI_1".into(),
            kind: ItemKind::Issue,
            number: Some(411),
            title: "Command palette: fuzzy match on paths".into(),
            url: None,
            repository: Some("acme/app".into()),
            content_id: Some("I_411".into()),
            assignees: Vec::new(),
            state: ItemState::Open,
            column_id: Some(column.into()),
            column_set_at: Some(set_at.into()),
            updated_at: String::new(),
        };
        Board {
            id: "PVT_1".into(),
            status_field_id: "PVTSSF_1".into(),
            title: "Board".into(),
            url: "https://github.com/users/acme/projects/1".into(),
            closed: false,
            columns: Vec::new(),
            items: vec![item],
            truncated: false,
        }
    }

    const BEFORE: &str = "2026-11-27T10:00:00Z";

    fn moved_back(at: Instant, pending: bool) -> HashMap<String, MoveBack> {
        let back = MoveBack {
            column: "todo".into(),
            from: (Some("in-progress".into()), Some(BEFORE.into())),
            at,
            pending,
        };
        HashMap::from([("PVTI_1".to_string(), back)])
    }

    fn column(board: &Board) -> &str {
        board.items[0].column_id.as_deref().unwrap()
    }

    #[test]
    fn a_read_that_still_has_the_item_where_it_was_keeps_it_in_todo() {
        let now = Instant::now();
        for pending in [true, false] {
            let mut moves = moved_back(now, pending);
            let mut stale = board_with_item_in("in-progress", BEFORE);
            keep_moves_back(&mut stale, &mut moves, now + Duration::from_secs(5));
            assert_eq!(column(&stale), "todo");
            assert!(moves.contains_key("PVTI_1"));
        }
        let mut moves = moved_back(now, false);
        let mut other_board = board_with_item_in("in-progress", BEFORE);
        other_board.items[0].id = "PVTI_2".into();
        keep_moves_back(&mut other_board, &mut moves, now);
        assert_eq!(column(&other_board), "in-progress");
        assert!(moves.contains_key("PVTI_1"), "its item is on another board");
    }

    #[test]
    fn a_read_that_shows_the_move_or_a_later_one_is_taken_as_it_is() {
        let now = Instant::now();
        let mut moves = moved_back(now, false);
        let mut shown = board_with_item_in("todo", "2026-11-27T10:06:00Z");
        keep_moves_back(&mut shown, &mut moves, now);
        assert_eq!(column(&shown), "todo");
        assert!(moves.is_empty());

        let mut moves = moved_back(now, true);
        let mut later = board_with_item_in("ready", "2026-11-27T10:07:00Z");
        keep_moves_back(&mut later, &mut moves, now);
        assert_eq!(column(&later), "ready", "a teammate moved it on since");
        assert!(moves.is_empty());
    }

    #[test]
    fn a_move_that_never_shows_lets_the_read_stand_once_github_has_answered() {
        let long_ago = Instant::now();
        let later = long_ago + MOVE_BACK_SHOWN_WITHIN + Duration::from_secs(1);
        let mut moves = moved_back(long_ago, true);
        let mut stale = board_with_item_in("in-progress", BEFORE);
        keep_moves_back(&mut stale, &mut moves, later);
        assert_eq!(column(&stale), "todo", "GitHub hasn't answered yet");

        let mut moves = moved_back(long_ago, false);
        let mut stale = board_with_item_in("in-progress", BEFORE);
        keep_moves_back(&mut stale, &mut moves, later);
        assert_eq!(column(&stale), "in-progress");
        assert!(moves.is_empty());
    }
}
