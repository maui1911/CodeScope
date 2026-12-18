//! The Control room (`docs/bots/README.md` §6): what needs you across the bots of every paired
//! host, their open cases, and how each host and its connectors stand. It takes the work-area
//! slot, like the Overview and the board.

use std::sync::Arc;

use codescope_bots_proto::api::{
    AskView, BotView, CaseView, ConnectorView, ScheduleView, Usage, UsageWindow,
};
use codescope_bots_proto::{AskOption, CaseKind, CaseStatus, Priority};
use codescope_core::Theme;
use codescope_core::bot_hosts::Approval;
use codescope_core::time::{secs_since, secs_until, span};
use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, Context, Hsla, InteractiveElement, IntoElement, MouseButton, MouseDownEvent,
    ParentElement, SharedString, StatefulInteractiveElement, Styled, div, px,
};

use crate::app::AppShell;
use crate::bot_connect::connect_block;
use crate::bot_mailbox::mailbox_block;
use crate::bot_proposed::proposed_block;
use crate::bots::{Answering, Link, LiveHost, initials, needs_you, now_secs};
use crate::proposal::{
    Effect, IssueView, MailView, ProposalView, RequestView, Standing, TicketView,
};
use crate::dialogs::settings::SettingsSection;
use crate::theme;

fn open_cases(hosts: &[LiveHost]) -> Vec<(&LiveHost, &CaseView)> {
    let mut cases: Vec<(&LiveHost, &CaseView)> = hosts
        .iter()
        .filter_map(|live| live.lists.as_ref().map(|lists| (live, lists)))
        .flat_map(|(live, lists)| lists.cases.iter().map(move |case| (live, case)))
        .filter(|(_, case)| case.kind != CaseKind::Host || case.status == CaseStatus::NeedsYou)
        .collect();
    cases.sort_by(|(_, a), (_, b)| {
        let needs = |case: &CaseView| case.status == CaseStatus::NeedsYou;
        needs(b)
            .cmp(&needs(a))
            .then_with(|| b.priority.cmp(&a.priority))
            .then_with(|| b.updated_at.cmp(&a.updated_at))
    });
    cases
}

pub(crate) fn age(at: &str, now: f64) -> String {
    match secs_since(at, now) {
        Some(secs) if secs < 60.0 => "now".to_string(),
        Some(secs) => span(secs),
        None => String::new(),
    }
}

fn reconciled(at: &str, now: f64) -> Option<String> {
    match age(at, now).as_str() {
        "" => None,
        "now" => Some("reconciled just now".to_string()),
        ago => Some(format!("reconciled {ago} ago")),
    }
}

fn not_read(hosts: &[LiveHost]) -> Vec<&LiveHost> {
    hosts.iter().filter(|live| live.lists.is_none()).collect()
}

pub(crate) fn label(text: impl Into<SharedString>, count: Option<usize>) -> gpui::Div {
    div()
        .flex()
        .flex_row()
        .gap(px(6.0))
        .pb(px(8.0))
        .text_size(px(10.0))
        .font(theme::font_mono())
        .text_color(theme::text_faint())
        .child(text.into())
        .children(count.map(|count| SharedString::from(count.to_string())))
}

pub(crate) fn badge(name: &str, theme: &Arc<Theme>) -> gpui::Div {
    div()
        .flex_shrink_0()
        .px(px(3.0))
        .rounded(px(3.0))
        .bg(theme::frost_10(theme))
        .text_size(px(9.0))
        .font(theme::font_mono())
        .text_color(theme::ink_dim(theme))
        .child(SharedString::from(initials(name)))
}

pub(crate) fn chip(text: &'static str, color: Hsla) -> gpui::Div {
    div()
        .flex_shrink_0()
        .px(px(5.0))
        .py(px(1.0))
        .border_1()
        .border_color(color)
        .rounded(px(3.0))
        .text_size(px(9.0))
        .font(theme::font_mono())
        .text_color(color)
        .child(text)
}

pub(crate) fn quiet_line(text: impl Into<SharedString>, color: Hsla) -> gpui::Div {
    div().text_size(px(12.0)).text_color(color).font(theme::font_sans()).child(text.into())
}

pub(crate) fn column(id: &'static str, theme: &Arc<Theme>) -> gpui::Stateful<gpui::Div> {
    let mut column = div()
        .id(id)
        .flex()
        .flex_col()
        .gap(px(10.0))
        .p(px(16.0))
        .min_w(px(0.0))
        .overflow_y_scroll()
        .border_r_1()
        .border_color(theme::divider(theme));
    column.style().min_size.height = Some(gpui::Length::Definite(px(0.0).into()));
    column
}

impl AppShell {
    /// The Control room, in the work-area slot while it is open.
    pub(crate) fn render_control_room(
        &self,
        theme: &Arc<Theme>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let hosts = &self.bots.hosts;
        let asks = needs_you(hosts);
        let cases = open_cases(hosts);
        let header = self.control_room_header(theme, &asks, &cases, cx);
        let room = div()
            .flex()
            .flex_col()
            .flex_grow()
            .size_full()
            .min_w(px(0.0))
            .bg(theme::canvas(theme))
            .text_color(theme::ink(theme))
            .child(header);
        if hosts.is_empty() {
            return room.child(self.no_hosts(theme, cx)).into_any_element();
        }
        let now = now_secs();
        let many = hosts.len() > 1;
        let unread = not_read(hosts);
        let unread_line = |live: &LiveHost, what: &str| {
            let text = format!("{} isn't read yet, so its {what} don't show.", live.name());
            quiet_line(text, theme::ink_dim(theme))
        };

        let mut needs = column("control-room-needs", theme)
            .flex_1()
            .child(label("NEEDS YOU", Some(asks.len())));
        if asks.is_empty() && unread.is_empty() {
            needs = needs.child(quiet_line("Nothing needs you.", theme::ink_dim(theme)));
        }
        needs = needs.children(unread.iter().map(|live| unread_line(live, "asks")));
        for (live, ask) in &asks {
            needs = needs.child(self.ask_card(live, ask, now, many, theme, cx));
        }

        let mut open = column("control-room-cases", theme)
            .flex_1()
            .child(label("OPEN CASES", Some(cases.len())));
        if cases.is_empty() && unread.is_empty() {
            open = open.child(quiet_line("No open cases.", theme::ink_dim(theme)));
        }
        open = open.children(unread.iter().map(|live| unread_line(live, "cases")));
        for (live, case) in &cases {
            open = open.child(case_card(live, case, now, many, theme));
        }

        let mut side = column("control-room-hosts", theme).w(px(300.0)).flex_shrink_0();
        for live in hosts {
            side = side.child(host_block(live, now, theme));
        }

        let mut body = div().flex().flex_row().flex_grow().child(needs).child(open).child(side);
        body.style().min_size.height = Some(gpui::Length::Definite(px(0.0).into()));
        room.child(body).into_any_element()
    }

    fn control_room_header(
        &self,
        theme: &Arc<Theme>,
        asks: &[(&LiveHost, &AskView)],
        cases: &[(&LiveHost, &CaseView)],
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let accent = theme::accent(theme);
        let hosts = &self.bots.hosts;
        let place = match hosts.as_slice() {
            [] => String::new(),
            [live] => format!("host {}", live.name()),
            many => format!("{} hosts", many.len()),
        };
        let unread = not_read(hosts).len();
        let open = match (unread == hosts.len(), cases.len()) {
            (true, _) => None,
            (false, 1) => Some("1 open case".to_string()),
            (false, n) => Some(format!("{n} open cases")),
        };
        let unread = match unread {
            0 => None,
            n if n == hosts.len() => Some("not read yet".to_string()),
            n => Some(format!("{n} not read yet")),
        };
        let mut parts: Vec<(String, Hsla)> = Vec::new();
        if !asks.is_empty() {
            let need = if asks.len() == 1 { "needs" } else { "need" };
            parts.push((format!("{} {need} you", asks.len()), theme::signal_warn()));
        }
        parts.extend(open.map(|open| (open, theme::ink(theme))));
        if !place.is_empty() {
            parts.push((place, theme::ink_dim(theme)));
        }
        parts.extend(unread.map(|unread| (unread, theme::signal_warn())));
        let parts = parts.into_iter().enumerate().flat_map(|(at, (text, color))| {
            let dot = (at > 0).then(|| div().text_color(theme::text_faint()).child("·"));
            dot.into_iter().chain([div().text_color(color).child(text)])
        });
        div()
            .flex_shrink_0()
            .h(px(56.0))
            .px(px(24.0))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .border_b_1()
            .border_color(theme::divider(theme))
            .child(
                div()
                    .px(px(7.0))
                    .py(px(3.0))
                    .border_1()
                    .border_color(accent)
                    .rounded(px(3.0))
                    .text_size(px(10.0))
                    .text_color(accent)
                    .font(theme::font_mono())
                    .child("CONTROL ROOM"),
            )
            .child(
                div()
                    .ml(px(16.0))
                    .flex()
                    .flex_row()
                    .gap(px(6.0))
                    .text_size(px(13.0))
                    .font(theme::font_sans())
                    .children(parts),
            )
            .child(div().flex_grow())
            .child(
                div()
                    .id("control-room-back")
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
                        cx.listener(|this, _, _, cx| this.set_show_control_room(false, cx)),
                    )
                    .child("← Back to workspace"),
            )
    }

    fn no_hosts(&self, theme: &Arc<Theme>, cx: &mut Context<Self>) -> impl IntoElement {
        let accent = theme::accent(theme);
        div()
            .flex()
            .flex_col()
            .flex_grow()
            .items_center()
            .justify_center()
            .gap(px(8.0))
            .child(
                div()
                    .text_size(px(18.0))
                    .text_color(theme::ink_dim(theme))
                    .font(theme::font_sans())
                    .child("No bot hosts yet"),
            )
            .child(
                div()
                    .text_size(px(12.0))
                    .text_color(theme::text_faint())
                    .font(theme::font_sans())
                    .child("Pair CodeScope with a host to see its bots here."),
            )
            .child(
                div()
                    .id("control-room-pair")
                    .mt(px(6.0))
                    .px(px(12.0))
                    .py(px(6.0))
                    .border_1()
                    .border_color(accent)
                    .rounded(px(4.0))
                    .text_size(px(12.5))
                    .text_color(accent)
                    .cursor_pointer()
                    .hover(move |s| s.bg(theme::frost_10(theme)))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, window, cx| {
                            this.open_settings_dialog(window, cx);
                            this.settings_show_section(SettingsSection::BotHosts, cx);
                        }),
                    )
                    .child("Open Settings → Bot hosts"),
            )
    }

    fn ask_card(
        &self,
        live: &LiveHost,
        ask: &AskView,
        now: f64,
        many: bool,
        theme: &Arc<Theme>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let bot = live.bot_name(&ask.asker);
        let lists = live.lists.as_ref();
        let case = lists.and_then(|lists| lists.cases.iter().find(|case| case.id == ask.case));
        let urgent = case.is_some_and(|case| case.priority == Priority::Urgent);
        let mut when = age(&ask.opened_at, now);
        if many {
            when = format!("{when} · {}", live.name());
        }
        let case_line = match case {
            Some(case) => format!("case {} · {}", case.id, case.title),
            None => format!("case {}", ask.case),
        };
        let (details, buttons, state) = self.ask_parts(live, &ask.id, &ask.options, theme, cx);
        div()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .p(px(14.0))
            .rounded(px(6.0))
            .border_1()
            .border_color(if urgent { theme::signal_warn() } else { theme::divider(theme) })
            .bg(theme::elevated(theme))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .text_size(px(12.0))
                    .child(badge(bot, theme))
                    .child(
                        div()
                            .text_color(theme::ink(theme))
                            .child(SharedString::from(bot.to_string())),
                    )
                    .child(div().text_color(theme::text_faint()).child("asks"))
                    .child(div().flex_grow())
                    .child(
                        div()
                            .text_size(px(11.0))
                            .font(theme::font_mono())
                            .text_color(if urgent {
                                theme::signal_warn()
                            } else {
                                theme::text_faint()
                            })
                            .child(when),
                    ),
            )
            .child(
                div()
                    .text_size(px(14.0))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(theme::ink(theme))
                    .child(ask.question.clone()),
            )
            .child(
                div()
                    .text_size(px(11.0))
                    .font(theme::font_mono())
                    .text_color(theme::text_faint())
                    .truncate()
                    .child(case_line),
            )
            .children(details)
            .when(!buttons.is_empty(), |s| {
                s.child(div().flex().flex_row().flex_wrap().gap(px(6.0)).children(buttons))
            })
            .children(state.map(|(text, color)| quiet_line(text, color)))
    }

    /// An open ask's option details, with the proposal it carries, its buttons, which answer it
    /// on a single click, and a line on where its answer stands or why it can't be given here.
    /// The option of a proposal approves it by the hash shown, through the PIN dialog for an
    /// `irreversible` one.
    pub(crate) fn ask_parts(
        &self,
        live: &LiveHost,
        ask: &str,
        options: &[AskOption],
        theme: &Arc<Theme>,
        cx: &mut Context<Self>,
    ) -> (Vec<AnyElement>, Vec<AnyElement>, Option<(String, Hsla)>) {
        let answering = live.answering.get(ask);
        let can_answer = live.can_answer();
        let sending = matches!(answering, Some(Answering::Sending | Answering::Sent));
        let proposal = live.proposal(ask);
        let mut details: Vec<AnyElement> = options
            .iter()
            .filter(|option| !option.detail.is_empty())
            .map(|option| {
                quiet_line(format!("{} · {}", option.key, option.detail), theme::ink_dim(theme))
                    .into_any_element()
            })
            .collect();
        if let Some(proposal) = &proposal {
            details.push(match (&proposal.itself, &proposal.proposed) {
                (Some(view), _) => {
                    self.self_block(live, ask, (proposal, view), sending, theme, cx)
                }
                (_, Some(view)) => proposed_block(proposal, view, now_secs(), theme),
                _ => match (&proposal.connects, &proposal.mailbox, &proposal.list) {
                    (Some(view), ..) => connect_block(proposal, view, now_secs(), theme),
                    (_, Some(view), _) => mailbox_block(proposal, view, now_secs(), theme),
                    (.., Some(view)) if !proposal.unreadable => {
                        self.list_block(live, ask, (proposal, view), sending, theme, cx)
                    }
                    _ => proposal_block(proposal, now_secs(), theme).into_any_element(),
                },
            });
        }
        let mut buttons: Vec<AnyElement> = options
            .iter()
            .map(|option| {
                let carried = proposal.as_ref().filter(|p| p.option == option.key);
                let items = carried.and_then(|proposal| {
                    let of = proposal.list.as_ref()?.rows.len();
                    Some((live.ticked_items(ask, &proposal.hash, of), of))
                });
                let none_ticked = items.as_ref().is_some_and(|(ticked, _)| ticked.is_empty());
                let approves = match &items {
                    Some((ticked, of)) => format!("approves {} of {of}", ticked.len()),
                    None => "approves".to_string(),
                };
                let enabled = !sending
                    && !none_ticked
                    && match carried {
                        Some(proposal) => live.can_approve() && proposal.approvable(),
                        None => can_answer,
                    };
                let approval = carried.map(|proposal| {
                    let ticked = live.ticked(ask, &proposal.hash).into_iter().collect();
                    let approval = Approval {
                        hash: proposal.hash.clone(),
                        rights: proposal.itself.is_some().then_some(ticked),
                        items: items.map(|(ticked, _)| ticked),
                        ..Default::default()
                    };
                    (approval, proposal.effect == Effect::Irreversible)
                });
                let needs_key = carried.is_some_and(|proposal| {
                    let connects = proposal.connects.as_ref();
                    proposal.mailbox.is_some() || connects.is_some_and(|it| it.key.is_some())
                });
                let (follow, id, key) = (live.follow, ask.to_string(), option.key.clone());
                let listener = cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    if event.click_count != 1 {
                        return;
                    }
                    match approval.clone() {
                        Some((approval, _)) if needs_key => {
                            let (id, key) = (id.clone(), key.clone());
                            this.open_key_dialog(follow, id, key, approval.hash, window, cx)
                        }
                        Some((approval, true)) => {
                            let (id, key) = (id.clone(), key.clone());
                            this.open_pin_dialog(follow, id, key, approval.hash, window, cx)
                        }
                        Some((approval, false)) => {
                            this.answer_ask(follow, id.clone(), key.clone(), Some(approval), cx);
                        }
                        None => this.answer_ask(follow, id.clone(), key.clone(), None, cx),
                    }
                });
                let accent = theme::accent(theme);
                let hover = theme::frost_10(theme);
                let id = format!("ask-{}-{}-{}", live.follow, ask, option.key);
                div()
                    .id(SharedString::from(id))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .px(px(10.0))
                    .py(px(5.0))
                    .rounded(px(4.0))
                    .text_size(px(12.5))
                    .when(option.recommended, |s| s.bg(accent).text_color(theme::canvas(theme)))
                    .when(!option.recommended, |s| {
                        s.border_1()
                            .border_color(theme::divider(theme))
                            .text_color(theme::ink(theme))
                    })
                    .when(enabled, move |s| {
                        s.cursor_pointer().on_mouse_down(MouseButton::Left, listener)
                    })
                    .when(enabled && option.recommended, |s| s.hover(|s| s.opacity(0.85)))
                    .when(enabled && !option.recommended, move |s| {
                        s.hover(move |s| s.bg(hover))
                    })
                    .when(!enabled, |s| s.opacity(0.45))
                    .child(
                        div()
                            .text_size(px(10.0))
                            .font(theme::font_mono())
                            .child(option.key.clone()),
                    )
                    .child(option.label.clone())
                    .when(carried.is_some(), |s| {
                        s.child(div().text_size(px(10.0)).opacity(0.8).child(approves))
                    })
                    .into_any_element()
            })
            .collect();
        let editable = proposal.as_ref().filter(|p| p.editable() && live.can_approve());
        if let Some(proposal) = editable
            && !sending
        {
            let (follow, id, shown) = (live.follow, ask.to_string(), proposal.clone());
            let hover = theme::frost_10(theme);
            buttons.push(
                div()
                    .id(SharedString::from(format!("ask-{}-{}-edit", live.follow, ask)))
                    .px(px(10.0))
                    .py(px(5.0))
                    .rounded(px(4.0))
                    .text_size(px(12.5))
                    .border_1()
                    .border_color(theme::divider(theme))
                    .text_color(theme::ink_dim(theme))
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                            if event.click_count == 1 {
                                this.open_edit_dialog(follow, id.clone(), &shown, window, cx);
                            }
                        }),
                    )
                    .child(format!("Edit {}…", proposal.id))
                    .into_any_element(),
            );
        }
        let waiting = proposal.as_ref().and_then(|proposal| {
            if !live.can_approve() {
                return Some(
                    "Approving needs a pairing with approve: pair again with \
                     --scopes read,chat,approve."
                        .to_string(),
                );
            }
            match proposal.standing {
                Standing::Checking => Some(format!(
                    "The host is checking {} first; it can be approved once the check is in.",
                    proposal.id
                )),
                Standing::CheckFailed => Some(format!(
                    "The check of {} failed, so it can't be approved: edit it, or choose \
                     another option.",
                    proposal.id
                )),
                _ => None,
            }
        });
        let state = match answering {
            Some(Answering::Sending) => Some(("Answering…".to_string(), theme::ink_dim(theme))),
            Some(Answering::Sent) => Some(("Answered.".to_string(), theme::signal_ok())),
            Some(Answering::Failed(why)) => {
                Some((format!("The answer didn't go through: {why}"), theme::danger()))
            }
            None if options.is_empty() => Some((
                "It takes a written answer, which CodeScope can't give yet.".to_string(),
                theme::ink_dim(theme),
            )),
            None if !can_answer => Some((
                "This pairing may only read: pair again with chat to answer.".to_string(),
                theme::ink_dim(theme),
            )),
            None => waiting.map(|text| (text, theme::ink_dim(theme))),
        };
        (details, buttons, state)
    }
}

/// A proposal as an ask shows it: what it runs and where, the check the host ran first, and
/// what choosing its option does.
fn proposal_block(proposal: &ProposalView, now: f64, theme: &Arc<Theme>) -> gpui::Div {
    let effect_color = match proposal.effect {
        Effect::Irreversible => theme::danger(),
        Effect::Outward => theme::signal_warn(),
        Effect::Change | Effect::Read => theme::accent(theme),
    };
    let word = match proposal.effect {
        Effect::Irreversible => "IRREVERSIBLE",
        Effect::Outward => "OUTWARD",
        Effect::Change => "CHANGE",
        Effect::Read => "READ",
    };
    let mut heading =
        format!("{} · {} on option {}", proposal.id, proposal.action, proposal.option);
    if let Some(target) = &proposal.target {
        heading.push_str(&format!(" · {target}"));
    }
    let left = proposal
        .valid_until
        .as_deref()
        .and_then(|until| secs_until(until, now))
        .filter(|secs| *secs > 0.0)
        .map(span);
    let what = match (&proposal.mail, &proposal.ticket) {
        (Some(_), _) => "message",
        (None, Some(ticket)) if ticket.reply => "reply",
        (None, Some(_)) => "note",
        (None, None) if proposal.issue.is_some() => "issue",
        (None, None) if proposal.request.is_some() => "request",
        (None, None) => "command",
    };
    let standing = match (&proposal.standing, left) {
        (Standing::Open, _) if proposal.unreadable => Some(
            "CodeScope can't read what this does, so it can't approve it.".to_string(),
        ),
        (Standing::Open, Some(left)) => Some(format!(
            "Choosing {} approves exactly this {what}, for another {left}{}.",
            proposal.option,
            if proposal.effect == Effect::Irreversible { ", with your PIN" } else { "" }
        )),
        (Standing::Open, None) => Some(format!(
            "Its hour is up: choosing {} now tells the bot to look again.",
            proposal.option
        )),
        (Standing::Settled(status), _) => Some(format!("It is {status}.")),
        _ => None,
    };
    div()
        .flex()
        .flex_col()
        .gap(px(6.0))
        .p(px(10.0))
        .rounded(px(6.0))
        .border_1()
        .border_color(effect_color)
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .text_size(px(11.0))
                .font(theme::font_mono())
                .text_color(theme::text_faint())
                .child(chip(word, effect_color))
                .child(SharedString::from(heading)),
        )
        .when(proposal.command_shown(), |s| {
            s.child(
                div()
                    .text_size(px(12.0))
                    .font(theme::font_mono())
                    .text_color(theme::ink(theme))
                    .child(SharedString::from(format!("$ {}", proposal.command))),
            )
        })
        .when_some(proposal.mail.as_ref(), |s, mail| s.child(mail_block(mail, theme)))
        .when_some(proposal.ticket.as_ref(), |s, ticket| s.child(ticket_block(ticket, theme)))
        .when_some(proposal.issue.as_ref(), |s, issue| s.child(issue_block(issue, theme)))
        .when_some(proposal.request.as_ref(), |s, request| s.child(request_block(request, theme)))
        .when_some(proposal.check.clone(), |s, check| {
            s.child(quiet_line("What its check says it would change:", theme::ink_dim(theme)))
                .child(
                    div()
                        .p(px(8.0))
                        .rounded(px(4.0))
                        .bg(theme::canvas(theme))
                        .text_size(px(12.0))
                        .font(theme::font_mono())
                        .child(SharedString::from(check)),
                )
        })
        .when(proposal.check_cut, |s| {
            s.child(quiet_line("The rest of the check is cut.", theme::ink_dim(theme)))
        })
        .children(standing.map(|text| quiet_line(text, theme::ink_dim(theme))))
}

/// The message a send proposal sends: who it goes to and from, its subject, its whole text, and
/// the Message-ID to look for once it went.
fn mail_block(mail: &MailView, theme: &Arc<Theme>) -> gpui::Div {
    let header = |label: &str, value: &str| {
        div()
            .flex()
            .flex_row()
            .gap(px(6.0))
            .text_size(px(12.0))
            .child(div().w(px(56.0)).text_color(theme::text_faint()).child(label.to_string()))
            .child(div().text_color(theme::ink(theme)).child(SharedString::from(value.to_string())))
    };
    div()
        .flex()
        .flex_col()
        .gap(px(4.0))
        .child(header("To", &mail.to))
        .child(header("From", &mail.from))
        .child(header("Subject", &mail.subject))
        .child(
            div()
                .p(px(8.0))
                .rounded(px(4.0))
                .bg(theme::canvas(theme))
                .text_size(px(12.5))
                .text_color(theme::ink(theme))
                .child(SharedString::from(mail.text.clone())),
        )
        .child(
            div()
                .text_size(px(11.0))
                .font(theme::font_mono())
                .text_color(theme::text_faint())
                .child(SharedString::from(format!("Message-ID <{}>", mail.message_id))),
        )
}

/// What a ticket proposal posts: the conversation, whom a reply goes to, and its whole text.
fn ticket_block(ticket: &TicketView, theme: &Arc<Theme>) -> gpui::Div {
    let header = |label: &str, value: &str| {
        div()
            .flex()
            .flex_row()
            .gap(px(6.0))
            .text_size(px(12.0))
            .child(div().w(px(56.0)).text_color(theme::text_faint()).child(label.to_string()))
            .child(div().text_color(theme::ink(theme)).child(SharedString::from(value.to_string())))
    };
    div()
        .flex()
        .flex_col()
        .gap(px(4.0))
        .child(header("Ticket", &ticket.on))
        .child(quiet_line(ticket.goes(), theme::ink_dim(theme)))
        .child(
            div()
                .p(px(8.0))
                .rounded(px(4.0))
                .bg(theme::canvas(theme))
                .text_size(px(12.5))
                .text_color(theme::ink(theme))
                .child(SharedString::from(ticket.text.clone())),
        )
}

/// What a `board.file` proposal files: the repository, the issue's title and its whole text.
/// A long title wraps: approving approves all of it.
fn issue_block(issue: &IssueView, theme: &Arc<Theme>) -> gpui::Div {
    let header = |label: &str, value: &str| {
        div()
            .flex()
            .flex_row()
            .gap(px(6.0))
            .text_size(px(12.0))
            .child(
                div()
                    .w(px(56.0))
                    .flex_none()
                    .text_color(theme::text_faint())
                    .child(label.to_string()),
            )
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .text_color(theme::ink(theme))
                    .child(SharedString::from(value.to_string())),
            )
    };
    div()
        .flex()
        .flex_col()
        .gap(px(4.0))
        .child(header("Repo", &issue.repo))
        .child(header("Title", &issue.title))
        .child(
            div()
                .p(px(8.0))
                .rounded(px(4.0))
                .bg(theme::canvas(theme))
                .text_size(px(12.5))
                .text_color(theme::ink(theme))
                .child(SharedString::from(issue.text.clone())),
        )
}

/// What a connection's change sends: the service, the address, and the whole body.
fn request_block(request: &RequestView, theme: &Arc<Theme>) -> gpui::Div {
    let boxed = |text: String| {
        div()
            .p(px(8.0))
            .rounded(px(4.0))
            .bg(theme::canvas(theme))
            .text_size(px(12.0))
            .font(theme::font_mono())
            .text_color(theme::ink(theme))
            .child(SharedString::from(text))
    };
    let how = match (&request.body, request.form) {
        (None, _) => "It sends nothing along.",
        (Some(_), false) => "It sends this along:",
        (Some(_), true) => "It sends this along, as a form:",
    };
    let dim = theme::ink_dim(theme);
    let mut head = vec![request.line.clone()];
    head.extend(request.headers.iter().cloned());
    div()
        .flex()
        .flex_col()
        .gap(px(4.0))
        .child(quiet_line(format!("Asks {}, with your key:", request.service), dim))
        .child(boxed(head.join("\n")))
        .child(quiet_line(how, dim))
        .children(request.body.clone().map(boxed))
}

fn case_card(
    live: &LiveHost,
    case: &CaseView,
    now: f64,
    many: bool,
    theme: &Arc<Theme>,
) -> impl IntoElement {
    let bot = live.bot_name(&case.bot);
    let mut when = age(&case.updated_at, now);
    if many {
        when = format!("{when} · {}", live.name());
    }
    let chip = match (case.status, case.priority) {
        (CaseStatus::NeedsYou, _) => Some(chip("NEEDS YOU", theme::signal_warn())),
        (_, Priority::Urgent) => Some(chip("URGENT", theme::signal_review())),
        _ => None,
    };
    div()
        .flex()
        .flex_row()
        .items_start()
        .gap(px(10.0))
        .p(px(12.0))
        .rounded(px(6.0))
        .border_1()
        .border_color(theme::divider(theme))
        .bg(theme::elevated(theme))
        .child(badge(bot, theme))
        .child(
            div()
                .flex()
                .flex_col()
                .flex_grow()
                .min_w(px(0.0))
                .gap(px(3.0))
                .child(
                    div()
                        .text_size(px(13.0))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(theme::ink(theme))
                        .child(case.title.clone()),
                )
                .when(!case.summary.is_empty(), |s| {
                    s.child(quiet_line(case.summary.clone(), theme::ink_dim(theme)))
                })
                .child(
                    div()
                        .text_size(px(11.0))
                        .font(theme::font_mono())
                        .text_color(theme::text_faint())
                        .child(SharedString::from(format!("{} · {}", case.id, bot))),
                ),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .flex_shrink_0()
                .items_end()
                .gap(px(4.0))
                .children(chip)
                .child(
                    div()
                        .text_size(px(11.0))
                        .font(theme::font_mono())
                        .text_color(theme::text_faint())
                        .child(when),
                ),
        )
}

/// Whether the internet reaches the page the host serves to phones.
fn has_public_phone_page(live: &LiveHost) -> bool {
    let features = live.lists.as_ref().map(|lists| lists.host.features.as_slice());
    features.unwrap_or_default().iter().any(|feature| feature == "phones_public")
}

fn host_block(live: &LiveHost, now: f64, theme: &Arc<Theme>) -> impl IntoElement {
    let (dot, state) = match &live.link {
        Link::Live => (theme::signal_ok(), "live".to_string()),
        Link::Connecting => (theme::text_faint(), "connecting…".to_string()),
        Link::Down(why) if live.read_while_down => {
            (theme::signal_warn(), format!("no live updates: {why}"))
        }
        Link::Down(why) => (theme::signal_warn(), why.to_string()),
    };
    let offers = live.offers_connectors();
    let version = live.lists.as_ref().map(|lists| format!("v{}", lists.host.version));
    let scopes: Vec<&str> = live.host.scopes.iter().map(|scope| scope.as_str()).collect();
    let connectors = live.lists.as_ref().map(|lists| lists.connectors.as_slice()).unwrap_or(&[]);
    let plan = live.lists.as_ref().and_then(|lists| lists.usage.as_ref());
    let plan = plan.map(|usage| plan_lines(usage, now)).unwrap_or_default();
    let schedules = live
        .lists
        .as_ref()
        .map(|lists| schedule_lines(&lists.schedules, &lists.bots, now))
        .unwrap_or_default();
    div()
        .flex()
        .flex_col()
        .gap(px(8.0))
        .pb(px(12.0))
        .child(label(format!("HOST {}", live.name().to_uppercase()), None))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .child(div().flex_shrink_0().size(px(6.0)).rounded_full().bg(dot))
                .child(
                    div()
                        .min_w(px(0.0))
                        .text_size(px(12.0))
                        .text_color(theme::ink(theme))
                        .child(SharedString::from(state)),
                ),
        )
        .child(
            div()
                .text_size(px(11.0))
                .font(theme::font_mono())
                .text_color(theme::text_faint())
                .child(SharedString::from(format!(
                    "{}may {}",
                    version.map(|version| format!("{version} · ")).unwrap_or_default(),
                    scopes.join(", ")
                ))),
        )
        .when(has_public_phone_page(live), |s| {
            s.child(quiet_line("The phone page is public.", theme::signal_warn()))
        })
        .children(live.error.as_ref().map(|why| {
            quiet_line(format!("Its lists can't be read: {why}"), theme::danger())
        }))
        .when(offers, |s| s.child(label("CONNECTORS", Some(connectors.len())).pt(px(8.0))))
        .when(offers && connectors.is_empty(), |s| {
            s.child(quiet_line("It has no connectors.", theme::ink_dim(theme)))
        })
        .children(connectors.iter().map(|connector| connector_row(connector, now, theme)))
        .when(!plan.is_empty(), |s| s.child(label("PLAN", None).pt(px(8.0))))
        .children(plan.into_iter().map(|(text, tone)| {
            let color = match tone {
                Tone::Plain => theme::ink_dim(theme),
                Tone::Warn => theme::signal_warn(),
                Tone::Danger => theme::danger(),
            };
            quiet_line(text, color)
        }))
        .when(!schedules.is_empty(), |s| {
            s.child(label("SCHEDULES", Some(schedules.len())).pt(px(8.0)))
        })
        .children(schedules.into_iter().map(|(text, tone)| {
            let color = match tone {
                Tone::Plain => theme::ink_dim(theme),
                Tone::Warn => theme::signal_warn(),
                Tone::Danger => theme::danger(),
            };
            quiet_line(text, color)
        }))
}

/// One line per watch with a schedule: whose it is, when it comes due next, and how its last
/// time went. A time missed while the host was down reads as a warning.
fn schedule_lines(
    schedules: &[ScheduleView],
    bots: &[BotView],
    now: f64,
) -> Vec<(String, Tone)> {
    schedules
        .iter()
        .map(|schedule| {
            let bot = bots.iter().find(|bot| bot.id == schedule.bot);
            let name = bot.map_or(schedule.bot.as_str(), |bot| bot.name.as_str());
            let head = format!("{name} · {}", schedule.watch);
            if schedule.paused {
                return (format!("{head}: paused"), Tone::Plain);
            }
            let next = schedule.next_due.as_deref().and_then(|at| secs_until(at, now));
            let next = next.map_or_else(|| "not due again".to_string(), |s| {
                format!("next in {}", span(s))
            });
            let last = schedule.last_due.as_deref().map(|at| age(at, now));
            let (last, tone) = match (schedule.last_outcome.as_deref(), last) {
                (Some("woke"), Some(at)) => (format!(" · last {at}: woke the bot"), Tone::Plain),
                (Some("skipped"), Some(at)) => {
                    (format!(" · last {at}: its precheck found nothing wrong"), Tone::Plain)
                }
                (Some("missed"), Some(at)) => {
                    (format!(" · missed {at}: the host was down past its grace"), Tone::Warn)
                }
                _ => (String::new(), Tone::Plain),
            };
            (format!("{head}: {next}{last}"), tone)
        })
        .collect()
}

/// How a line about the plan reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tone {
    Plain,
    Warn,
    Danger,
}

/// What the Control room says about the plan the host's bots share: what stops them, how full
/// each window is, each bot's share of the 5-hour window, and how many wakes wait on it.
fn plan_lines(usage: &Usage, now: f64) -> Vec<(String, Tone)> {
    let mut lines = Vec::new();
    if usage.signed_out.is_some() {
        let text = "Signed out: no bot on the subscription runs until the host has a new token.";
        lines.push((text.to_string(), Tone::Danger));
    }
    if let Some(until) = usage.limit_until.as_deref() {
        let left = secs_until(until, now).map_or_else(String::new, |s| format!(" in {}", span(s)));
        let text = format!("Plan limit: wakes on the subscription wait until it resets{left}.");
        lines.push((text, Tone::Danger));
    }
    let window = |name: &str, window: &Option<UsageWindow>| {
        let window = window.as_ref()?;
        let resets = window.resets_at.as_deref().and_then(|at| secs_until(at, now));
        let resets = resets.map_or_else(String::new, |s| format!(", resets in {}", span(s)));
        Some((format!("{name} {:.0} %{resets}", window.percent), window.percent))
    };
    let windows: Vec<(String, f64)> = [
        window("5-hour", &usage.five_hour),
        window("week", &usage.seven_day),
    ]
    .into_iter()
    .flatten()
    .collect();
    let read = usage.fresh && !windows.is_empty();
    if read {
        let fullest = windows.iter().map(|(_, percent)| *percent).fold(0.0, f64::max);
        let tone = if fullest >= 85.0 { Tone::Warn } else { Tone::Plain };
        let text: Vec<&str> = windows.iter().map(|(text, _)| text.as_str()).collect();
        lines.push((text.join(" · "), tone));
    }
    // A window the reading lacks holds background work as no reading does.
    let missing = match (&usage.five_hour, &usage.seven_day) {
        _ if !read => Some("No plan reading"),
        (None, _) => Some("No reading of the 5-hour window"),
        (_, None) => Some("No reading of the week"),
        _ => None,
    };
    if let Some(missing) = missing {
        let why = match usage.unread.as_deref() {
            Some(why) if !read => format!(" ({why})"),
            _ => String::new(),
        };
        let warned = usage.warned_until.as_deref().and_then(|at| secs_until(at, now));
        let (said, tone) = match (usage.background_without_reading, warned) {
            (false, _) => ("background work waits".to_string(), Tone::Warn),
            (true, None) => ("background work runs on its bots' budgets".to_string(), Tone::Plain),
            (true, Some(left)) => (
                format!(
                    "background work waits {}, a wake heard the plan is near a limit",
                    span(left)
                ),
                Tone::Warn,
            ),
        };
        lines.push((format!("{missing}{why}: {said}."), tone));
    }
    let shares: Vec<String> = usage
        .bots
        .iter()
        .filter(|share| share.five_hour > 0.0)
        .map(|share| match share.five_hour {
            points if points < 0.5 => format!("{} <1 %", share.bot),
            points => format!("{} {points:.0} %", share.bot),
        })
        .collect();
    if !shares.is_empty() {
        let text = format!("Bots' share of this 5-hour window: {}", shares.join(", "));
        lines.push((text, Tone::Plain));
    }
    match usage.held.len() {
        0 => {}
        1 => lines.push(("1 wake waits on the plan.".to_string(), Tone::Plain)),
        n => lines.push((format!("{n} wakes wait on the plan."), Tone::Plain)),
    }
    lines
}

fn connector_row(connector: &ConnectorView, now: f64, theme: &Arc<Theme>) -> impl IntoElement {
    let dot = if connector.ok { theme::signal_ok() } else { theme::signal_warn() };
    let mut about = connector.kind.clone();
    let when = connector.reconciled_at.as_deref().and_then(|at| reconciled(at, now));
    if let Some(when) = when {
        about = format!("{about} · {when}");
    }
    let last = connector.last_event_at.as_deref().map_or_else(String::new, |at| age(at, now));
    let problems: Vec<AnyElement> = connector
        .problems
        .iter()
        .map(|(part, why)| quiet_line(format!("{part}: {why}"), theme::danger()).into_any_element())
        .collect();
    div()
        .flex()
        .flex_row()
        .gap(px(8.0))
        .child(div().flex_shrink_0().mt(px(5.0)).size(px(6.0)).rounded_full().bg(dot))
        .child(
            div()
                .flex()
                .flex_col()
                .flex_grow()
                .min_w(px(0.0))
                .child(
                    div()
                        .text_size(px(12.5))
                        .text_color(theme::ink(theme))
                        .child(connector.name.clone()),
                )
                .child(
                    div()
                        .text_size(px(11.0))
                        .font(theme::font_mono())
                        .text_color(theme::text_faint())
                        .child(SharedString::from(about)),
                )
                .children(problems),
        )
        .child(
            div()
                .flex_shrink_0()
                .text_size(px(11.0))
                .font(theme::font_mono())
                .text_color(theme::text_faint())
                .child(SharedString::from(last)),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_schedule_says_when_it_comes_due_and_how_its_last_time_went() {
        let now = codescope_core::time::parse_iso8601_secs("2026-12-13T12:00:00Z").unwrap();
        let schedule = |watch: &str, paused, outcome: Option<&str>| ScheduleView {
            bot: "herald".into(),
            watch: watch.into(),
            cron: "0 7 * * 1-5".into(),
            tz: "Europe/Amsterdam".into(),
            paused,
            precheck: None,
            next_due: Some("2026-12-14T06:00:00Z".into()),
            last_due: outcome.map(|_| "2026-12-13T06:00:00Z".into()),
            last_outcome: outcome.map(str::to_string),
        };
        let bots = [BotView {
            id: "herald".into(),
            name: "Herald".into(),
            purpose: String::new(),
            paused: false,
            working: false,
            new: false,
            by_default: false,
            open_cases: 0,
            needs_you: 0,
        }];
        let lines = schedule_lines(
            &[
                schedule("briefing", false, None),
                schedule("woke", false, Some("woke")),
                schedule("quiet", false, Some("skipped")),
                schedule("late", false, Some("missed")),
                schedule("week", true, Some("woke")),
            ],
            &bots,
            now,
        );
        let ago = age("2026-12-13T06:00:00Z", now);
        let next = "next in 18 h";
        assert_eq!(
            lines,
            [
                ("Herald · briefing: next in 18 h".to_string(), Tone::Plain),
                (format!("Herald · woke: next in 18 h · last {ago}: woke the bot"), Tone::Plain),
                (
                    format!(
                        "Herald · quiet: {next} · last {ago}: its precheck found nothing \
                         wrong"
                    ),
                    Tone::Plain
                ),
                (
                    format!(
                        "Herald · late: {next} · missed {ago}: the host was down past its \
                         grace"
                    ),
                    Tone::Warn
                ),
                ("Herald · week: paused".to_string(), Tone::Plain),
            ]
        );
    }

    #[test]
    fn the_plan_says_what_stops_the_bots_how_full_it_is_and_who_used_it() {
        use codescope_bots_proto::api::{HeldWake, UsageShare};

        let now = codescope_core::time::parse_iso8601_secs("2026-12-13T12:00:00Z").unwrap();
        let window = |percent, resets_at: &str| {
            Some(UsageWindow { percent, resets_at: Some(resets_at.to_string()) })
        };
        let mut usage = Usage {
            five_hour: window(42.4, "2026-12-13T14:20:00Z"),
            seven_day: window(63.0, "2026-12-16T12:00:00Z"),
            fresh: true,
            ..Usage::default()
        };
        assert_eq!(
            plan_lines(&usage, now),
            [("5-hour 42 %, resets in 2 h · week 63 %, resets in 3 d".to_string(), Tone::Plain)]
        );
        usage.five_hour = window(91.0, "2026-12-13T14:20:00Z");
        usage.limit_until = Some("2026-12-13T14:20:00Z".into());
        let share =
            |bot: &str, five_hour| UsageShare { bot: bot.into(), five_hour, seven_day: 1.0 };
        usage.bots = vec![share("sentinel", 4.6), share("concierge", 0.2)];
        usage.held = vec![
            HeldWake {
                wake: "w_9".into(),
                case: "c_4".into(),
                bot: "sentinel".into(),
                priority: Priority::Urgent,
                why: "plan_limit".into(),
            };
            2
        ];
        let lines = plan_lines(&usage, now);
        let texts: Vec<&str> = lines.iter().map(|(text, _)| text.as_str()).collect();
        assert_eq!(
            texts,
            [
                "Plan limit: wakes on the subscription wait until it resets in 2 h.",
                "5-hour 91 %, resets in 2 h · week 63 %, resets in 3 d",
                "Bots' share of this 5-hour window: sentinel 5 %, concierge <1 %",
                "2 wakes wait on the plan.",
            ]
        );
        assert_eq!(lines[0].1, Tone::Danger);
        assert_eq!(lines[1].1, Tone::Warn, "a window past 85 % warns");
        let unread = Usage {
            unread: Some("https://api.anthropic.com/api/oauth/usage answers 401".into()),
            signed_out: Some("2026-12-13T11:00:00Z".into()),
            ..Usage::default()
        };
        let lines = plan_lines(&unread, now);
        assert_eq!(lines[0].1, Tone::Danger);
        assert!(lines[0].0.starts_with("Signed out:"));
        assert_eq!(
            lines[1].0,
            "No plan reading (https://api.anthropic.com/api/oauth/usage answers 401): background \
             work waits."
        );
        let mut allowed = Usage { background_without_reading: true, ..Usage::default() };
        let lines = plan_lines(&allowed, now);
        assert_eq!(lines[0].0, "No plan reading: background work runs on its bots' budgets.");
        assert_eq!(lines[0].1, Tone::Plain);
        let in_two_hours = codescope_core::time::iso8601_from_unix_secs(now as i64 + 7_200);
        allowed.warned_until = Some(in_two_hours);
        let lines = plan_lines(&allowed, now);
        assert_eq!(
            lines[0].0,
            "No plan reading: background work waits 2 h, a wake heard the plan is near a limit."
        );
        assert_eq!(lines[0].1, Tone::Warn);
        allowed.fresh = true;
        allowed.five_hour = Some(UsageWindow { percent: 10.0, resets_at: None });
        let lines = plan_lines(&allowed, now);
        assert_eq!(lines[0].0, "5-hour 10 %");
        assert_eq!(
            lines[1].0,
            "No reading of the week: background work waits 2 h, a wake heard the plan is near a \
             limit."
        );
    }

    #[test]
    fn an_age_reads_now_under_a_minute_and_nothing_for_a_bad_time() {
        let now = codescope_core::time::parse_iso8601_secs("2026-12-12T10:06:30Z").unwrap();
        assert_eq!(age("2026-12-12T10:06:00Z", now), "now");
        assert_eq!(age("2026-12-12T10:00:00Z", now), "6 min");
        assert_eq!(age("soon", now), "");
    }

    #[test]
    fn a_reconcile_reads_just_now_under_a_minute_and_nothing_for_a_bad_time() {
        let now = codescope_core::time::parse_iso8601_secs("2026-12-12T10:06:30Z").unwrap();
        let said = |at| reconciled(at, now);
        assert_eq!(said("2026-12-12T10:06:00Z").as_deref(), Some("reconciled just now"));
        assert_eq!(said("2026-12-12T10:00:00Z").as_deref(), Some("reconciled 6 min ago"));
        assert_eq!(said("soon"), None);
    }
}
