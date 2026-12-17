//! Draws a bot's page (see [`crate::bot_page`]): a header, the Chat, Cases and Memory tabs (the
//! last in [`crate::bot_memory`]), a timeline and the composer that writes on it.

use std::sync::Arc;

use codescope_bots_proto::api::{BotView, CaseDetail, CaseView};
use codescope_bots_proto::{CaseKind, CaseStatus, Priority};
use codescope_core::Theme;
use codescope_core::bot_hosts::CaseMove;
use codescope_core::markdown::{self, Block};
use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, Context, Hsla, InteractiveElement, IntoElement, KeyDownEvent, MouseButton,
    MouseDownEvent, ParentElement, SharedString, StatefulInteractiveElement, Styled, Window, div,
    px, relative,
};

use crate::app::AppShell;
use crate::bot_page::{BotPage, BotTab, ChatOn, Entry, Line, Tone, Who, case_order, drawn, lines};
use crate::bots::{LiveHost, now_secs};
use crate::control_room::{age, badge, chip, column, label, quiet_line};
use crate::text_area::{TextArea, render_text_area};
use crate::text_field::focused_caret_style;
use crate::theme;

pub(crate) fn button(
    id: impl Into<SharedString>,
    text: impl Into<SharedString>,
    theme: &Arc<Theme>,
) -> gpui::Stateful<gpui::Div> {
    let hover = theme::frost_10(theme);
    div()
        .id(id.into())
        .flex_shrink_0()
        .px(px(10.0))
        .py(px(4.0))
        .rounded(px(4.0))
        .border_1()
        .border_color(theme::divider(theme))
        .text_size(px(12.0))
        .text_color(theme::ink(theme))
        .cursor_pointer()
        .hover(move |s| s.bg(hover))
        .child(text.into())
}

/// A line of the timeline that reads or shows more of it.
fn timeline_link(
    id: &'static str,
    text: impl Into<SharedString>,
    theme: &Arc<Theme>,
) -> gpui::Stateful<gpui::Div> {
    let hover = theme::frost_10(theme);
    div()
        .id(id)
        .flex_shrink_0()
        .px(px(8.0))
        .py(px(3.0))
        .rounded(px(4.0))
        .text_size(px(12.0))
        .text_color(theme::accent(theme))
        .cursor_pointer()
        .hover(move |s| s.bg(hover))
        .child(text.into())
}

fn status_chip(case: &CaseView) -> Option<gpui::Div> {
    match (case.status, case.priority) {
        (CaseStatus::NeedsYou, _) => Some(chip("NEEDS YOU", theme::signal_warn())),
        (CaseStatus::Resolved, _) => Some(chip("RESOLVED", theme::signal_ok())),
        (_, Priority::Urgent) => Some(chip("URGENT", theme::signal_review())),
        _ => None,
    }
}

fn tone_color(tone: Tone) -> Hsla {
    match tone {
        Tone::Quiet => theme::text_faint(),
        Tone::Good => theme::signal_ok(),
        Tone::Bad => theme::danger(),
    }
}

fn when_line(at: &str, now: f64) -> gpui::Div {
    div()
        .flex_shrink_0()
        .text_size(px(10.5))
        .font(theme::font_mono())
        .text_color(theme::text_faint())
        .child(SharedString::from(age(at, now)))
}

impl AppShell {
    /// A bot's page, in the work-area slot while it is open.
    pub(crate) fn render_bot_page(
        &self,
        theme: &Arc<Theme>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let page = self.bot_page.as_ref().expect("render_bot_page needs a bot page");
        let live = self.bot_page_host();
        let bot = live.and_then(|live| live.lists.as_ref()?.bots.iter().find(|b| b.id == page.bot));
        let mut room = div()
            .flex()
            .flex_col()
            .flex_grow()
            .size_full()
            .min_w(px(0.0))
            .bg(theme::canvas(theme))
            .text_color(theme::ink(theme))
            .child(self.bot_header(page, live, bot, theme, cx));
        let Some(live) = live else {
            let gone = "Its host isn't paired any more. Pair it again in Settings → Bot hosts.";
            return room.child(div().p(px(24.0)).child(quiet_line(gone, theme::ink_dim(theme))))
                .into_any_element();
        };
        room = room.child(self.bot_tabs(page, theme, cx));
        if let Some(why) = &page.error {
            let said = format!("The host can't be read: {why}");
            let line = quiet_line(said, theme::danger());
            room = room.child(div().px(px(24.0)).py(px(6.0)).child(line));
        }
        let body = match page.tab {
            BotTab::Chat => self.bot_chat(page, live, theme, window, cx),
            BotTab::Cases => self.bot_cases(page, live, theme, window, cx),
            BotTab::Memory => self.bot_memory(page, live, theme, cx),
        };
        room.child(body).into_any_element()
    }

    fn bot_header(
        &self,
        page: &BotPage,
        live: Option<&LiveHost>,
        bot: Option<&BotView>,
        theme: &Arc<Theme>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let accent = theme::accent(theme);
        let name = live.map_or(page.bot.as_str(), |live| live.bot_name(&page.bot)).to_string();
        let (dot, state) = match bot {
            Some(bot) if bot.paused => (theme::text_faint(), "paused"),
            Some(bot) if bot.working => (accent, "working"),
            Some(bot) if bot.needs_you > 0 => (theme::signal_warn(), "needs you"),
            Some(bot) if bot.new => (theme::text_faint(), "not finished"),
            Some(_) => (theme::signal_ok(), "quiet"),
            None => (theme::text_faint(), "not read yet"),
        };
        let purpose = bot.map(|bot| crate::bots::clip(&bot.purpose, 200)).unwrap_or_default();
        div()
            .flex_shrink_0()
            .h(px(64.0))
            .px(px(24.0))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(10.0))
            .border_b_1()
            .border_color(theme::divider(theme))
            .child(badge(&name, theme))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .min_w(px(0.0))
                    .gap(px(2.0))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .text_size(px(16.0))
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .child(SharedString::from(name)),
                            )
                            .child(chip("BOT", accent))
                            .child(div().size(px(6.0)).rounded_full().bg(dot))
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .text_color(theme::ink_dim(theme))
                                    .child(state),
                            ),
                    )
                    .when(!purpose.is_empty(), |s| {
                        s.child(
                            div()
                                .text_size(px(12.0))
                                .text_color(theme::ink_dim(theme))
                                .truncate()
                                .child(SharedString::from(purpose)),
                        )
                    }),
            )
            .child(div().flex_grow())
            .when(bot.is_some() && live.is_some_and(LiveHost::can_make_bots), |s| {
                let text = if page.removing { "Removing…" } else { "Remove…" };
                s.child(
                    button("bot-page-remove", text, theme)
                        .text_color(theme::ink_dim(theme))
                        .when(page.removing, |s| s.opacity(0.45))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, event: &MouseDownEvent, window, cx| {
                                if event.click_count == 1 {
                                    this.remove_bot(window, cx);
                                }
                            }),
                        ),
                )
            })
            .child(
                div()
                    .id("bot-page-back")
                    .flex_shrink_0()
                    .px(px(10.0))
                    .py(px(5.0))
                    .rounded(px(4.0))
                    .text_size(px(13.0))
                    .text_color(accent)
                    .cursor_pointer()
                    .hover(move |s| s.bg(theme::frost_10(theme)))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| this.close_bot_page(cx)),
                    )
                    .child("← Back to workspace"),
            )
    }

    fn bot_tabs(
        &self,
        page: &BotPage,
        theme: &Arc<Theme>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let open = page.cases.as_ref().map(|cases| {
            cases.iter().filter(|case| case.status != CaseStatus::Resolved).count()
        });
        let tab = |id: &'static str, text: String, which: BotTab, cx: &mut Context<Self>| {
            let on = page.tab == which;
            div()
                .id(id)
                .px(px(4.0))
                .py(px(8.0))
                .border_b_2()
                .border_color(if on { theme::accent(theme) } else { gpui::transparent_black() })
                .text_size(px(13.0))
                .text_color(if on { theme::ink(theme) } else { theme::ink_dim(theme) })
                .cursor_pointer()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| this.set_bot_tab(which, cx)),
                )
                .child(SharedString::from(text))
        };
        let cases = match open {
            Some(open) if open > 0 => format!("Cases {open}"),
            _ => "Cases".to_string(),
        };
        div()
            .flex_shrink_0()
            .px(px(24.0))
            .flex()
            .flex_row()
            .gap(px(18.0))
            .border_b_1()
            .border_color(theme::divider(theme))
            .child(tab("bot-tab-chat", "Chat".to_string(), BotTab::Chat, cx))
            .child(tab("bot-tab-cases", cases, BotTab::Cases, cx))
            .child(tab("bot-tab-memory", crate::bot_memory::tab_title(page), BotTab::Memory, cx))
    }

    fn bot_chat(
        &self,
        page: &BotPage,
        live: &LiveHost,
        theme: &Arc<Theme>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let detail = page.shown_detail();
        let title = match (&page.chat, detail) {
            (ChatOn::New, _) => "A new conversation".to_string(),
            (_, Some(detail)) => detail.case.title.clone(),
            (_, None) if page.cases.is_none() || page.shown().is_some() => "Reading…".to_string(),
            (_, None) => "No conversation yet".to_string(),
        };
        let bar = div()
            .flex_shrink_0()
            .px(px(24.0))
            .py(px(8.0))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .child(
                div()
                    .flex_grow()
                    .min_w(px(0.0))
                    .truncate()
                    .text_size(px(13.0))
                    .text_color(theme::ink_dim(theme))
                    .child(SharedString::from(title)),
            )
            .children(detail.and_then(|detail| status_chip(&detail.case)))
            .when(page.chat != ChatOn::New && detail.is_some(), |s| {
                s.child(button("bot-chat-new", "New conversation", theme).on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| this.new_bot_chat(cx)),
                ))
            });
        let timeline = match detail {
            Some(detail) => self.timeline(page, live, detail, theme, cx).into_any_element(),
            None => {
                let name = live.bot_name(&page.bot).to_string();
                let said = format!("Write to {name} below to start a conversation.");
                div().flex_grow().p(px(24.0)).child(quiet_line(said, theme::ink_dim(theme)))
                    .into_any_element()
            }
        };
        let placeholder = format!("Write to {}…", live.bot_name(&page.bot));
        div()
            .flex()
            .flex_col()
            .flex_grow()
            .min_h(px(0.0))
            .child(bar)
            .child(timeline)
            .child(self.composer(page, live, placeholder, theme, window, cx))
            .into_any_element()
    }

    fn bot_cases(
        &self,
        page: &BotPage,
        live: &LiveHost,
        theme: &Arc<Theme>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let now = now_secs();
        let mut list = column("bot-cases-list", theme).w(px(320.0)).flex_shrink_0();
        match page.cases.as_deref() {
            None => list = list.child(quiet_line("Reading…", theme::ink_dim(theme))),
            Some([]) => list = list.child(quiet_line("No cases yet.", theme::ink_dim(theme))),
            Some(cases) => {
                list = list.child(label("CASES", Some(cases.len())));
                for case in case_order(cases) {
                    let selected = page.selected.as_deref() == Some(case.id.as_str());
                    list = list.child(self.case_row(case, selected, now, theme, cx));
                }
            }
        }
        let right = match page.shown_detail() {
            Some(detail) => {
                let name = live.bot_name(&page.bot);
                let placeholder = format!("Write to {name} about this case…");
                div()
                    .flex()
                    .flex_col()
                    .flex_grow()
                    .min_w(px(0.0))
                    .min_h(px(0.0))
                    .child(self.case_head(page, live, &detail.case, theme, cx))
                    .child(self.timeline(page, live, detail, theme, cx))
                    .child(self.composer(page, live, placeholder, theme, window, cx))
                    .into_any_element()
            }
            None => {
                let said = if page.selected.is_some() { "Reading…" } else { "Pick a case." };
                div().flex_grow().p(px(24.0)).child(quiet_line(said, theme::ink_dim(theme)))
                    .into_any_element()
            }
        };
        let mut body = div().flex().flex_row().flex_grow().child(list).child(right);
        body.style().min_size.height = Some(gpui::Length::Definite(px(0.0).into()));
        body.into_any_element()
    }

    fn case_row(
        &self,
        case: &CaseView,
        selected: bool,
        now: f64,
        theme: &Arc<Theme>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let hover = theme::frost_10(theme);
        let id = case.id.clone();
        let kind = match case.kind {
            _ if case.background => "background",
            CaseKind::Chat => "chat",
            CaseKind::Incident => "incident",
            CaseKind::Support => "support",
            CaseKind::Host => "host",
        };
        div()
            .id(SharedString::from(format!("bot-case-{}", case.id)))
            .flex()
            .flex_col()
            .gap(px(3.0))
            .p(px(10.0))
            .rounded(px(6.0))
            .border_1()
            .border_color(if selected { theme::accent(theme) } else { theme::divider(theme) })
            .bg(theme::elevated(theme))
            .cursor_pointer()
            .hover(move |s| s.bg(hover))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| this.select_bot_case(id.clone(), cx)),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_start()
                    .gap(px(6.0))
                    .child(
                        div()
                            .flex_grow()
                            .min_w(px(0.0))
                            .text_size(px(13.0))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(if case.status == CaseStatus::Resolved {
                                theme::ink_dim(theme)
                            } else {
                                theme::ink(theme)
                            })
                            .child(case.title.clone()),
                    )
                    .children(status_chip(case)),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .text_size(px(11.0))
                    .font(theme::font_mono())
                    .text_color(theme::text_faint())
                    .child(SharedString::from(format!("{} · {kind}", case.id)))
                    .child(div().flex_grow())
                    .child(SharedString::from(age(&case.updated_at, now))),
            )
    }

    fn case_head(
        &self,
        page: &BotPage,
        live: &LiveHost,
        case: &CaseView,
        theme: &Arc<Theme>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let movable = case.kind != CaseKind::Host && live.can_answer();
        // `attach` acts as the bot, so it is offered on the bot's own open cases only.
        let attachable = case.status != CaseStatus::Resolved
            && case.kind != CaseKind::Host
            && live.host.attach_command(&page.bot, &case.id).is_some();
        let (host, bot, id) = (live.host.clone(), page.bot.clone(), case.id.clone());
        let (text, to) = if case.status == CaseStatus::Resolved {
            ("Reopen", CaseMove::Reopen)
        } else {
            ("Resolve myself", CaseMove::Resolve)
        };
        let mut about = vec![case.id.clone(), format!("{:?}", case.priority).to_lowercase()];
        // Every case holds `codescope:case/<id>`, which says nothing the id doesn't.
        let subjects = case.subjects.iter().filter(|s| !s.starts_with("codescope:"));
        about.extend(subjects.take(2).cloned());
        if case.tainted {
            about.push("outside text".to_string());
        }
        div()
            .flex_shrink_0()
            .px(px(20.0))
            .py(px(10.0))
            .flex()
            .flex_col()
            .gap(px(4.0))
            .border_b_1()
            .border_color(theme::divider(theme))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex_grow()
                            .min_w(px(0.0))
                            .text_size(px(15.0))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child(case.title.clone()),
                    )
                    .children(status_chip(case))
                    .when(attachable, |s| {
                        s.child(
                            button("bot-case-terminal", "Open in terminal", theme).on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                                    if event.click_count == 1 {
                                        this.open_case_terminal(&host, &bot, &id, window, cx);
                                    }
                                }),
                            ),
                        )
                    })
                    .when(movable, |s| {
                        s.child(
                            button("bot-case-move", text, theme)
                                .when(page.moving, |s| s.opacity(0.45))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                                        if event.click_count == 1 {
                                            this.move_bot_case(to, cx);
                                        }
                                    }),
                                ),
                        )
                    }),
            )
            .child(
                div()
                    .text_size(px(11.0))
                    .font(theme::font_mono())
                    .text_color(theme::text_faint())
                    .truncate()
                    .child(SharedString::from(crate::bots::clip(&about.join(" · "), 160))),
            )
            .when(!case.summary.is_empty(), |s| {
                s.child(quiet_line(case.summary.clone(), theme::ink_dim(theme)))
            })
    }

    fn timeline(
        &self,
        page: &BotPage,
        live: &LiveHost,
        detail: &CaseDetail,
        theme: &Arc<Theme>,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let now = now_secs();
        let name = |id: &str| live.bot_name(id).to_string();
        let entries = lines(&detail.timeline, &live.host.device_id, &name);
        let mut list = div()
            .id("bot-timeline")
            .flex()
            .flex_col()
            .flex_grow()
            .gap(px(10.0))
            .px(px(24.0))
            .py(px(14.0))
            .min_w(px(0.0))
            .overflow_y_scroll()
            .track_scroll(&page.scroll);
        list.style().min_size.height = Some(gpui::Length::Definite(px(0.0).into()));
        if entries.is_empty() {
            list = list.child(quiet_line("Nothing on it yet.", theme::ink_dim(theme)));
        }
        let (earlier, entries, later) = drawn(&entries, page.reading_back);
        if earlier > 0 {
            let said = format!("{earlier} earlier entries aren't shown.");
            list = list.child(quiet_line(said, theme::ink_dim(theme)));
        } else if detail.older.is_some() {
            let said = match page.reading_earlier {
                true => "Reading earlier entries…",
                false => "Read earlier entries",
            };
            list = list.child(
                timeline_link("bot-timeline-earlier", said, theme).on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| this.read_earlier_entries(cx)),
                ),
            );
        }
        for entry in entries {
            list = list.child(self.entry(live, &detail.case, entry, now, theme, cx));
        }
        if later > 0 {
            let said = format!("{later} later entries aren't shown. Show the newest");
            list = list.child(
                timeline_link("bot-timeline-newest", said, theme)
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, _, cx| this.show_newest_entries(cx)),
                    ),
            );
        }
        list
    }

    fn entry(
        &self,
        live: &LiveHost,
        case: &CaseView,
        entry: &Entry,
        now: f64,
        theme: &Arc<Theme>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match &entry.line {
            Line::Said { who, text } => {
                let (name, mine) = match who {
                    Who::You => ("You".to_string(), true),
                    Who::YouOn(on) => (format!("You · {on}"), true),
                    Who::Bot(bot) => (live.bot_name(bot).to_string(), false),
                };
                // A row sizes a bubble to its text on one line, so one that wraps gets a width
                // of its own; else its lines spill under its border. That width is a basis the
                // row shrinks, as the text's height is taken before a cap on it (#658).
                // A character from Hangul on up counts as two: most there are full width.
                let columns: usize =
                    text.chars().map(|c| if c >= '\u{1100}' { 2 } else { 1 }).sum();
                // A bot writes Markdown; what you typed shows as you typed it.
                let blocks = if mine { Vec::new() } else { markdown::blocks(text) };
                let plain = blocks.iter().all(|block| matches!(block, Block::Paragraph(_)));
                let wraps = columns > 60 || text.contains('\n') || !plain;
                let bubble = div()
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .min_w(px(0.0))
                    .when(wraps, |s| s.flex_basis(px(640.0)))
                    .px(px(12.0))
                    .py(px(8.0))
                    .rounded(px(8.0))
                    .bg(if mine { theme::frost_10(theme) } else { theme::elevated(theme) })
                    .border_1()
                    .border_color(theme::divider(theme))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap(px(8.0))
                            .text_size(px(11.0))
                            .text_color(theme::text_faint())
                            .child(SharedString::from(name))
                            .child(when_line(&entry.at, now)),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(6.0))
                            .text_size(px(13.5))
                            .when(mine, |s| s.child(SharedString::from(text.clone())))
                            .children(
                                blocks.into_iter().map(|b| crate::bot_message::block(b, theme)),
                            ),
                    );
                let room = div().flex_shrink_0().w(relative(0.25));
                let row = div().flex().flex_row().items_start();
                let row = match mine {
                    true => row.justify_end().child(room).child(bubble),
                    false => row.child(bubble).child(room),
                };
                row.into_any_element()
            }
            Line::Event { source, title, body, outside } => div()
                .flex()
                .flex_col()
                .gap(px(4.0))
                .p(px(10.0))
                .rounded(px(6.0))
                .border_1()
                .border_color(theme::divider(theme))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .text_size(px(11.0))
                        .font(theme::font_mono())
                        .text_color(theme::text_faint())
                        .child(SharedString::from(source.clone()))
                        .when(*outside, |s| s.child(chip("OUTSIDE TEXT", theme::signal_warn())))
                        .child(div().flex_grow())
                        .child(when_line(&entry.at, now)),
                )
                .when(!title.is_empty(), |s| {
                    s.child(
                        div()
                            .text_size(px(13.0))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child(SharedString::from(title.clone())),
                    )
                })
                .when(!body.is_empty(), |s| {
                    s.child(quiet_line(body.clone(), theme::ink_dim(theme)))
                })
                .into_any_element(),
            Line::Evidence { read, command, output, cut, failed } => div()
                .flex()
                .flex_col()
                .gap(px(6.0))
                .p(px(10.0))
                .rounded(px(6.0))
                .border_1()
                .border_color(theme::divider(theme))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .text_size(px(11.0))
                        .font(theme::font_mono())
                        .text_color(theme::text_faint())
                        .child(chip("EVIDENCE", theme::accent(theme)))
                        .child(SharedString::from(read.clone()))
                        .when(*failed, |s| s.child(chip("FAILED", theme::danger())))
                        .child(div().flex_grow())
                        .child(when_line(&entry.at, now)),
                )
                .child(
                    div()
                        .text_size(px(12.0))
                        .font(theme::font_mono())
                        .text_color(theme::ink_dim(theme))
                        .child(SharedString::from(format!("$ {command}"))),
                )
                .when(!output.is_empty(), |s| {
                    s.child(
                        div()
                            .p(px(8.0))
                            .rounded(px(4.0))
                            .bg(theme::elevated(theme))
                            .text_size(px(12.0))
                            .font(theme::font_mono())
                            .child(SharedString::from(output.clone())),
                    )
                })
                .when(*cut, |s| {
                    s.child(quiet_line("The rest is cut.", theme::ink_dim(theme)))
                })
                .into_any_element(),
            Line::Run { title, command, output, cut, chip: word, tone, why } => div()
                .flex()
                .flex_col()
                .gap(px(6.0))
                .p(px(10.0))
                .rounded(px(6.0))
                .border_1()
                .border_color(match tone {
                    Tone::Bad => theme::danger(),
                    _ => theme::divider(theme),
                })
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .text_size(px(11.0))
                        .font(theme::font_mono())
                        .text_color(theme::text_faint())
                        .child(chip(word, tone_color(*tone)))
                        .child(SharedString::from(title.clone()))
                        .child(div().flex_grow())
                        .child(when_line(&entry.at, now)),
                )
                .when(!command.is_empty(), |s| {
                    s.child(
                        div()
                            .text_size(px(12.0))
                            .font(theme::font_mono())
                            .text_color(theme::ink_dim(theme))
                            .child(SharedString::from(format!("$ {command}"))),
                    )
                })
                .children(why.clone().map(|why| quiet_line(why, tone_color(*tone))))
                .when(!output.is_empty(), |s| {
                    s.child(
                        div()
                            .p(px(8.0))
                            .rounded(px(4.0))
                            .bg(theme::elevated(theme))
                            .text_size(px(12.0))
                            .font(theme::font_mono())
                            .child(SharedString::from(output.clone())),
                    )
                })
                .when(*cut, |s| {
                    s.child(quiet_line("The rest is cut.", theme::ink_dim(theme)))
                })
                .into_any_element(),
            Line::Ask { id, asker, question, options, expires } => {
                let open = case.open_asks.iter().any(|open| open == id);
                let (details, buttons, state) = if open {
                    self.ask_parts(live, id, options, theme, cx)
                } else {
                    (Vec::new(), Vec::new(), None)
                };
                let expiry = expires.as_ref().filter(|_| open).map(|(at, fallback)| {
                    let left = codescope_core::time::secs_until(at, now)
                        .filter(|secs| *secs > 0.0)
                        .map(codescope_core::time::span);
                    match left {
                        Some(left) => format!("In {left} without an answer, {fallback} counts."),
                        None => format!("Without an answer, {fallback} counts."),
                    }
                });
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .p(px(12.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(if open { theme::signal_warn() } else { theme::divider(theme) })
                    .bg(theme::elevated(theme))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(6.0))
                            .text_size(px(11.0))
                            .text_color(theme::text_faint())
                            .child(SharedString::from(format!(
                                "{} asks",
                                live.bot_name(asker)
                            )))
                            .child(div().flex_grow())
                            .child(when_line(&entry.at, now)),
                    )
                    .child(
                        div()
                            .text_size(px(14.0))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child(SharedString::from(question.clone())),
                    )
                    .when(!open, |s| {
                        let keys: Vec<String> = options
                            .iter()
                            .map(|option| format!("{} · {}", option.key, option.label))
                            .collect();
                        s.child(quiet_line(keys.join("   "), theme::ink_dim(theme)))
                    })
                    .children(details)
                    .when(!buttons.is_empty(), |s| {
                        s.child(div().flex().flex_row().flex_wrap().gap(px(6.0)).children(buttons))
                    })
                    .children(expiry.map(|text| quiet_line(text, theme::text_faint())))
                    .children(state.map(|(text, color)| quiet_line(text, color)))
                    .into_any_element()
            }
            Line::Note { text, tone } => div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .text_size(px(11.5))
                .font(theme::font_mono())
                .text_color(tone_color(*tone))
                .child(div().size(px(4.0)).flex_shrink_0().rounded_full().bg(tone_color(*tone)))
                // A long line wraps, and leaves the dot and the time their room.
                .child(div().flex_1().min_w(px(0.0)).child(SharedString::from(text.clone())))
                .child(div().flex_shrink_0().child(when_line(&entry.at, now)))
                .into_any_element(),
        }
    }

    fn composer(
        &self,
        page: &BotPage,
        live: &LiveHost,
        placeholder: String,
        theme: &Arc<Theme>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let accent = theme::accent(theme);
        let footer = div().flex_shrink_0().px(px(24.0)).py(px(12.0)).border_t_1()
            .border_color(theme::divider(theme));
        if !live.can_answer() {
            let said = "This pairing may only read: pair again with chat to write.";
            return footer.child(quiet_line(said, theme::ink_dim(theme)));
        }
        let focused = page.focus.is_focused(window);
        let sending = page.sending.as_ref().is_some_and(|sending| !sending.done);
        let caret = focused_caret_style(theme, self.text_blink_phase && focused);
        let field = div()
            .id("bot-composer")
            .flex_grow()
            .min_w(px(0.0))
            .px_3()
            .py(px(8.0))
            .min_h(px(34.0))
            .overflow_hidden()
            .bg(theme::elevated(theme))
            .border_1()
            .border_color(if focused { accent } else { theme::divider(theme) })
            .rounded(px(6.0))
            .text_size(px(13.0))
            .flex()
            .track_focus(&page.focus)
            .on_key_down(cx.listener(composer_key))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, window, cx| {
                    let Some(page) = this.bot_page.as_mut() else {
                        return;
                    };
                    page.focus.focus(window);
                    if let Some(index) = page.composer.index_for_window_point(event.position) {
                        page.composer.set_caret(index);
                    }
                    this.wake_text_blink(cx);
                    cx.notify();
                }),
            )
            .child(render_text_area(
                &page.composer,
                SharedString::from(placeholder),
                caret.typing(&page.focus),
            ));
        let send = button("bot-composer-send", if sending { "Sending…" } else { "Send" }, theme)
            .when(sending || page.composer.is_empty() || page.destination().is_none(), |s| {
                s.opacity(0.45)
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| this.send_bot_message(cx)),
            );
        let retry = page.sending.as_ref().is_some_and(|sending| sending.done);
        let note = match &page.send_error {
            Some(why) if retry => {
                Some((format!("Not sent: {why} Press ⏎ to try again."), theme::danger()))
            }
            Some(why) => Some((why.clone(), theme::danger())),
            None => None,
        };
        footer
            .child(div().flex().flex_row().items_end().gap(px(8.0)).child(field).child(send))
            .child(
                div()
                    .pt(px(4.0))
                    .text_size(px(10.5))
                    .font(theme::font_mono())
                    .text_color(theme::text_faint())
                    .child("⏎ send · ⇧⏎ new line"),
            )
            .children(note.map(|(text, color)| quiet_line(text, color)))
    }
}

/// Keys typed in the composer. Chords with Ctrl, Alt or the platform key, but a paste, go on to
/// the app's shortcuts.
fn composer_key(
    shell: &mut AppShell,
    event: &KeyDownEvent,
    _: &mut Window,
    cx: &mut Context<AppShell>,
) {
    let keystroke = &event.keystroke;
    if crate::text_field::is_paste_chord(keystroke) {
        cx.stop_propagation();
        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
            shell.edit_bot_composer(cx, |field| field.insert_str(&text));
        }
        return;
    }
    let mods = &keystroke.modifiers;
    if mods.control || mods.alt || mods.platform {
        return;
    }
    let handled = match keystroke.key.as_str() {
        "enter" if mods.shift => edit(shell, cx, TextArea::newline),
        "enter" => {
            shell.send_bot_message(cx);
            true
        }
        "up" => edit(shell, cx, TextArea::move_up),
        "down" => edit(shell, cx, TextArea::move_down),
        "escape" => false,
        "backspace" => edit(shell, cx, TextArea::backspace),
        "delete" => edit(shell, cx, TextArea::delete_forward),
        "left" => edit(shell, cx, TextArea::move_left),
        "right" => edit(shell, cx, TextArea::move_right),
        "home" => edit(shell, cx, TextArea::move_home),
        "end" => edit(shell, cx, TextArea::move_end),
        "space" => edit(shell, cx, |field| {
            field.insert_char(' ');
            true
        }),
        _ => {
            let typed: String = keystroke
                .key_char
                .as_deref()
                .unwrap_or_default()
                .chars()
                .filter(|c| !c.is_control())
                .collect();
            !typed.is_empty() && edit(shell, cx, |field| field.insert_str(&typed))
        }
    };
    if handled {
        cx.stop_propagation();
    }
}

fn edit(
    shell: &mut AppShell,
    cx: &mut Context<AppShell>,
    change: impl FnOnce(&mut TextArea) -> bool,
) -> bool {
    shell.edit_bot_composer(cx, change);
    true
}
