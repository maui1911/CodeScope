//! New-bot dialog: a name, and a line on what the owner wants if they know it already. The host
//! makes the bot, which then speaks first in a chat of its own (`docs/bots/new-bot.md` §1).

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use codescope_bots_proto::api::BotMade;
use codescope_core::Theme;
use codescope_core::bot_hosts::{self, HostError};
use gpui::{
    AppContext as _, Context, FocusHandle, InteractiveElement, IntoElement, KeyDownEvent,
    MouseButton, MouseDownEvent, ParentElement, SharedString, Styled, Window, anchored, deferred,
    div, point, prelude::FluentBuilder as _, px,
};

use crate::app::{AppShell, ToastKind};
use crate::text_area::{TextArea, render_text_area};
use crate::text_field::{TextField, focused_caret_style, render_input_content};
use crate::theme;

static NEXT_MAKING: AtomicU64 = AtomicU64::new(1);

/// The most characters of a name, as the host takes it.
const NAME_MAX: usize = 40;
const NOTE_ROWS: usize = 4;
/// The name the bot that takes what goes to no other starts with.
const CHIEF: &str = "Chief";
const CHIEF_IS: &str = "Make it your Chief";
const CHIEF_DOES: &str = "It takes what you send to no other bot: it answers, gives the chat to \
                          the bot it belongs with, or asks you to make one.";
/// What an owner can begin with; each only opens the conversation.
const SENTENCES: [&str; 4] = [
    "Watch something, and tell me when it is wrong.",
    "Take in what arrives, and sort it out.",
    "Tell me regularly how things are.",
    "Do a chore I keep putting off.",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NewBotField {
    Name,
    Note,
}

pub struct NewBotDialogState {
    pub focus_handle: FocusHandle,
    /// This device's id on the host the bot comes on, which names the host across follows.
    pub device: String,
    pub host_name: String,
    pub name: TextField,
    pub note: TextArea,
    pub focused: NewBotField,
    /// Whether it takes what the owner sends to no other bot; `None` when that isn't offered.
    pub chief: Option<bool>,
    pub error: Option<String>,
    /// The request in flight; a result for another belongs to a dialog that was closed.
    pub making: Option<u64>,
    /// The same for as long as nothing is typed, so trying again makes no second bot.
    client_id: String,
}

/// What a try to make a bot sent. The same again finishes that one, where the host got halfway or
/// its answer got lost, and makes no second bot.
#[derive(Debug, Clone)]
pub struct NewBotTry {
    device: String,
    name: String,
    note: String,
    chief: bool,
    client_id: String,
}

fn client_id() -> String {
    format!("b_{}", uuid::Uuid::new_v4().simple())
}

/// What the dialog opens with, on a host that `offers` Chief and has `bots` of them: a try that
/// failed before, as it was, or else Chief for the first bot of a host.
fn opens_with(again: Option<NewBotTry>, offers: bool, bots: usize) -> (Option<bool>, NewBotTry) {
    if let Some(again) = again {
        // The host may have made it already, and offers it no more.
        return ((offers || again.chief).then_some(again.chief), again);
    }
    let chief = offers && bots == 0;
    let first = NewBotTry {
        device: String::new(),
        name: if chief { CHIEF.to_string() } else { String::new() },
        note: String::new(),
        chief,
        client_id: client_id(),
    };
    (offers.then_some(chief), first)
}

/// The name in the dialog once Chief is ticked or not: what the owner typed stays.
fn name_with(chief: bool, name: &str) -> Option<&'static str> {
    match (chief, name.trim()) {
        (true, "") => Some(CHIEF),
        (false, CHIEF) => Some(""),
        _ => None,
    }
}

impl AppShell {
    /// Open the dialog for a bot on the host this device is `device` on.
    pub fn open_new_bot_dialog(
        &mut self,
        device: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let live = self.bots.hosts.iter().find(|live| live.host.device_id == device);
        let Some((host_name, offers, bots)) = live.map(|live| {
            let bots = live.lists.as_ref().map_or(0, |lists| lists.bots.len());
            (live.name().to_string(), live.offers_chief(), bots)
        }) else {
            return;
        };
        if self.new_bot_dialog.is_some() {
            return;
        }
        let focus_handle = cx.focus_handle();
        focus_handle.focus(window);
        // gpui hands the focus to the root's `track_focus` on the click that opened this.
        window.prevent_default();
        let again = self.new_bot_again.clone().filter(|again| again.device == device);
        let (chief, first) = opens_with(again, offers, bots);
        self.new_bot_dialog = Some(NewBotDialogState {
            focus_handle,
            device,
            host_name,
            name: TextField::with_text(first.name),
            note: TextArea::with_rows(NOTE_ROWS, first.note),
            focused: NewBotField::Name,
            chief,
            error: None,
            making: None,
            client_id: first.client_id,
        });
        cx.notify();
    }

    pub fn cancel_new_bot_dialog(&mut self, cx: &mut Context<Self>) {
        if self.new_bot_dialog.take().is_some() {
            cx.notify();
        }
    }

    pub fn submit_new_bot_dialog(&mut self, cx: &mut Context<Self>) {
        let Some(state) = self.new_bot_dialog.as_mut() else {
            return;
        };
        if state.making.is_some() {
            return;
        }
        let name = state.name.text().trim().to_string();
        let refused = if name.is_empty() {
            Some("Give it a name.".to_string())
        } else if name.chars().count() > NAME_MAX {
            Some(format!("A name is at most {NAME_MAX} characters."))
        } else {
            None
        };
        if refused.is_some() {
            state.error = refused;
            state.focused = NewBotField::Name;
            cx.notify();
            return;
        }
        let device = state.device.clone();
        let live = self.bots.hosts.iter().find(|live| live.host.device_id == device);
        let Some((host, follow)) = live.map(|live| (live.host.clone(), live.follow)) else {
            state.error = Some("CodeScope no longer follows this host.".to_string());
            cx.notify();
            return;
        };
        let note = Some(state.note.text().trim().to_string()).filter(|note| !note.is_empty());
        let making = NEXT_MAKING.fetch_add(1, Ordering::Relaxed);
        let request = state.client_id.clone();
        let chief = state.chief == Some(true);
        let tried = NewBotTry {
            device: device.clone(),
            name: state.name.text().to_string(),
            note: state.note.text().to_string(),
            chief,
            client_id: request.clone(),
        };
        state.making = Some(making);
        state.error = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let asked = name.clone();
            let made = cx
                .background_spawn(async move {
                    let version = env!("CARGO_PKG_VERSION");
                    bot_hosts::make_bot(&host, version, &asked, note.as_deref(), chief, &request)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.read_lists(follow, cx);
                this.finish_new_bot(making, tried, made, cx);
            });
        })
        .detach();
    }

    fn finish_new_bot(
        &mut self,
        making: u64,
        tried: NewBotTry,
        made: Result<BotMade, HostError>,
        cx: &mut Context<Self>,
    ) {
        let (device, name) = (tried.device.clone(), tried.name.trim().to_string());
        match &made {
            Err(_) => self.new_bot_again = Some(tried),
            // Another one may have failed since.
            Ok(_) => {
                self.new_bot_again.take_if(|again| again.client_id == tried.client_id);
            }
        }
        let open = self.new_bot_dialog.as_mut().filter(|state| state.making == Some(making));
        match (made, open) {
            (Ok(made), Some(_)) => {
                self.new_bot_dialog = None;
                self.open_bot_page(device, made.bot, cx);
            }
            // The dialog was closed meanwhile: say it, and leave what is on screen.
            (Ok(_), None) => {
                let detail = "It speaks first in its own chat, under Bots.";
                self.push_toast(ToastKind::Ok, format!("{name} is there"), Some(detail.into()), cx);
            }
            (Err(why), Some(state)) => {
                state.making = None;
                state.error = Some(why.to_string());
            }
            (Err(why), None) => {
                let title = format!("No word that {name} was made");
                let detail = format!("{why} Open New bot to try again: that makes no second one.");
                self.push_toast(ToastKind::Err, title, Some(detail.into()), cx);
            }
        }
        cx.notify();
    }

    fn edit_new_bot(
        &mut self,
        cx: &mut Context<Self>,
        name: impl FnOnce(&mut TextField) -> bool,
        note: impl FnOnce(&mut TextArea) -> bool,
    ) {
        let Some(state) = self.new_bot_dialog.as_mut() else {
            return;
        };
        if state.making.is_some() {
            return;
        }
        let before = (state.name.text().to_string(), state.note.text().to_string());
        let edited = match state.focused {
            NewBotField::Name => name(&mut state.name),
            NewBotField::Note => note(&mut state.note),
        };
        if !edited {
            return;
        }
        if (state.name.text(), state.note.text()) != (before.0.as_str(), before.1.as_str()) {
            state.error = None;
            state.client_id = client_id();
        }
        self.wake_text_blink(cx);
        cx.notify();
    }

    fn focus_new_bot_field(&mut self, field: NewBotField, cx: &mut Context<Self>) {
        if let Some(state) = self.new_bot_dialog.as_mut()
            && state.focused != field
        {
            state.focused = field;
            self.wake_text_blink(cx);
            cx.notify();
        }
    }

    fn turn_chief(&mut self, cx: &mut Context<Self>) {
        let Some(state) = self.new_bot_dialog.as_mut().filter(|state| state.making.is_none())
        else {
            return;
        };
        let Some(chief) = state.chief.as_mut() else {
            return;
        };
        *chief = !*chief;
        if let Some(name) = name_with(*chief, state.name.text()) {
            state.name = TextField::with_text(name);
        }
        state.error = None;
        state.client_id = client_id();
        cx.notify();
    }

    fn begin_new_bot_with(&mut self, sentence: &str, cx: &mut Context<Self>) {
        self.focus_new_bot_field(NewBotField::Note, cx);
        self.edit_new_bot(
            cx,
            |_| false,
            |note| {
                note.set_text(sentence);
                true
            },
        );
    }

    pub fn render_new_bot_dialog(
        &self,
        window: &mut Window,
        theme: &Arc<Theme>,
        cx: &mut Context<Self>,
    ) -> Option<gpui::AnyElement> {
        let state = self.new_bot_dialog.as_ref()?;
        let viewport = window.viewport_size();

        let divider = theme::divider(theme);
        let ink = theme::ink(theme);
        let ink_dim = theme::ink_dim(theme);
        let ink_ghost = theme::ink_ghost(theme);
        let frost = theme::frost_10(theme);
        let accent = theme::accent(theme);
        let canvas = theme::canvas(theme);
        let can_submit = state.making.is_none() && !state.name.text().trim().is_empty();

        let header = div()
            .flex()
            .flex_col()
            .gap_1()
            .px_5()
            .pt_5()
            .child(div().text_size(px(11.0)).text_color(accent).child("BOTS"))
            .child(div().text_size(px(20.0)).text_color(ink).child("New bot"))
            .child(
                div().text_size(px(12.0)).text_color(theme::ink_muted(theme)).child(format!(
                    "It starts on {} knowing nothing and reaching nothing. It asks you what it \
                     is for, and then proposes who it will be; you tick what it may reach.",
                    state.host_name
                )),
            );
        let label =
            |text: &'static str| div().text_size(px(11.0)).text_color(ink_ghost).child(text);
        let caret = |field: NewBotField| {
            let focused = state.focused == field;
            let mut style = focused_caret_style(theme, self.text_blink_phase);
            style.show_caret = focused && self.text_blink_phase;
            if focused { style.typing(&state.focus_handle) } else { style }
        };
        let frame = |id: &'static str, field: NewBotField| {
            div()
                .id(id)
                .px_3()
                .bg(canvas)
                .border_1()
                .border_color(if state.focused == field { accent } else { divider })
                .rounded(px(6.0))
                .text_size(px(13.0))
        };
        let name = frame("new-bot-name", NewBotField::Name)
            .h(px(34.0))
            .flex()
            .items_center()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    this.focus_new_bot_field(NewBotField::Name, cx);
                    let at = event.position;
                    let place = |field: &mut TextField| match field.index_for_window_point(at) {
                        Some(index) => {
                            field.set_caret(index);
                            true
                        }
                        None => false,
                    };
                    this.edit_new_bot(cx, place, |_| false);
                }),
            )
            .child(render_input_content(
                &state.name,
                SharedString::from("Herald"),
                caret(NewBotField::Name),
            ));
        let note = frame("new-bot-note", NewBotField::Note)
            .py(px(8.0))
            .min_h(px(64.0))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    this.focus_new_bot_field(NewBotField::Note, cx);
                    let at = event.position;
                    let place = |area: &mut TextArea| match area.index_for_window_point(at) {
                        Some(index) => {
                            area.set_caret(index);
                            true
                        }
                        None => false,
                    };
                    this.edit_new_bot(cx, |_| false, place);
                }),
            )
            .child(render_text_area(
                &state.note,
                SharedString::from("Tell me every morning what happened overnight"),
                caret(NewBotField::Note),
            ));
        let sentences = SENTENCES.iter().enumerate().map(|(at, sentence)| {
            div()
                .id(("new-bot-sentence", at))
                .px(px(6.0))
                .py(px(3.0))
                .rounded(px(4.0))
                .text_size(px(12.0))
                .text_color(ink_dim)
                .cursor_pointer()
                .hover(move |s| s.bg(frost).text_color(ink))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.begin_new_bot_with(sentence, cx);
                    }),
                )
                .child(*sentence)
        });
        let chief = state.chief.map(|on| {
            div()
                .id("new-bot-chief")
                .flex()
                .flex_row()
                .items_start()
                .gap(px(8.0))
                .mb(px(6.0))
                .p(px(8.0))
                .rounded(px(6.0))
                .border_1()
                .border_color(if on { accent } else { divider })
                .cursor_pointer()
                .hover(move |s| s.bg(frost))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        cx.stop_propagation();
                        this.turn_chief(cx);
                    }),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .mt(px(2.0))
                        .size(px(14.0))
                        .rounded(px(3.0))
                        .border_1()
                        .border_color(if on { accent } else { divider })
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(10.0))
                        .text_color(canvas)
                        .when(on, |s| s.bg(accent).child("✓")),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .min_w(px(0.0))
                        .child(div().text_size(px(13.0)).text_color(ink).child(CHIEF_IS))
                        .child(
                            div()
                                .text_size(px(12.0))
                                .text_color(theme::ink_muted(theme))
                                .child(CHIEF_DOES),
                        ),
                )
        });
        let body = div()
            .px_5()
            .flex()
            .flex_col()
            .gap_1()
            .children(chief)
            .child(label("Name"))
            .child(name)
            .child(div().h(px(6.0)))
            .child(label("What you want it to do, if you know already"))
            .child(note)
            // A Chief's own work is settled.
            .when(state.chief != Some(true), |s| {
                s.child(div().h(px(6.0))).child(label("Or begin with")).children(sentences)
            });

        let message: Option<(SharedString, gpui::Hsla)> =
            match (&state.error, state.making.is_some()) {
                (_, true) => Some(("Making it…".into(), ink_dim)),
                (Some(err), false) => Some((err.clone().into(), theme::danger())),
                (None, false) => None,
            };

        let cancel_btn = div()
            .id("new-bot-cancel")
            .px_4()
            .py_2()
            .text_size(px(13.0))
            .text_color(ink_dim)
            .border_1()
            .border_color(divider)
            .rounded(px(6.0))
            .cursor_pointer()
            .hover(move |s| s.bg(frost).text_color(ink))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    cx.stop_propagation();
                    this.cancel_new_bot_dialog(cx);
                }),
            )
            .child(if state.making.is_some() { "Close" } else { "Cancel" });
        let mut make_btn = div()
            .id("new-bot-ok")
            .px_4()
            .py_2()
            .text_size(px(13.0))
            .text_color(if can_submit { canvas } else { ink_ghost })
            .bg(if can_submit { accent } else { divider })
            .rounded(px(6.0));
        if can_submit {
            make_btn = make_btn.cursor_pointer().on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    cx.stop_propagation();
                    this.submit_new_bot_dialog(cx);
                }),
            );
        }

        let card = div()
            .flex()
            .flex_col()
            .gap_3()
            .w(px(520.0))
            .bg(theme::elevated(theme))
            .border_1()
            .border_color(divider)
            .rounded_lg()
            .shadow_lg()
            .pb_2()
            .track_focus(&state.focus_handle)
            .key_context("NewBotDialog")
            .on_key_down(cx.listener(handle_key_down))
            .on_mouse_down(MouseButton::Left, cx.listener(|_, _, _, cx| cx.stop_propagation()))
            .child(header)
            .child(body)
            .children(message.map(|(text, color)| {
                div().px_5().text_size(px(12.0)).text_color(color).child(text)
            }))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .justify_end()
                    .gap_2()
                    .px_5()
                    .pb_5()
                    .child(cancel_btn)
                    .child(make_btn.child("Make it")),
            );

        let backdrop = div()
            .w(viewport.width)
            .h(viewport.height)
            .flex()
            .items_center()
            .justify_center()
            .bg(gpui::hsla(0.0, 0.0, 0.0, 0.55))
            .occlude()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| this.cancel_new_bot_dialog(cx)),
            )
            .child(card);

        Some(
            deferred(anchored().position(point(px(0.0), px(0.0))).child(backdrop))
                .with_priority(10)
                .into_any_element(),
        )
    }
}

fn handle_key_down(
    shell: &mut AppShell,
    event: &KeyDownEvent,
    _window: &mut Window,
    cx: &mut Context<AppShell>,
) {
    cx.stop_propagation();
    let keystroke = &event.keystroke;
    if crate::text_field::is_paste_chord(keystroke) {
        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
            let line = text.lines().next().unwrap_or_default().trim().to_string();
            shell.edit_new_bot(cx, |name| name.insert_str(&line), |note| note.insert_str(&text));
        }
        return;
    }
    let focused = shell.new_bot_dialog.as_ref().map(|state| state.focused);
    match keystroke.key.as_str() {
        "escape" => shell.cancel_new_bot_dialog(cx),
        "enter" if keystroke.modifiers.shift && focused == Some(NewBotField::Note) => {
            shell.edit_new_bot(cx, |_| false, TextArea::newline)
        }
        "enter" => shell.submit_new_bot_dialog(cx),
        "tab" => {
            let next = match focused {
                Some(NewBotField::Name) => NewBotField::Note,
                _ => NewBotField::Name,
            };
            shell.focus_new_bot_field(next, cx);
        }
        "backspace" => shell.edit_new_bot(cx, TextField::backspace, TextArea::backspace),
        "delete" => shell.edit_new_bot(cx, TextField::delete_forward, TextArea::delete_forward),
        "left" => shell.edit_new_bot(cx, TextField::move_left, TextArea::move_left),
        "right" => shell.edit_new_bot(cx, TextField::move_right, TextArea::move_right),
        "up" => shell.edit_new_bot(cx, |_| false, TextArea::move_up),
        "down" => shell.edit_new_bot(cx, |_| false, TextArea::move_down),
        "home" => shell.edit_new_bot(cx, TextField::move_home, TextArea::move_home),
        "end" => shell.edit_new_bot(cx, TextField::move_end, TextArea::move_end),
        _ => {
            let typed: String = keystroke
                .key_char
                .as_deref()
                .unwrap_or_default()
                .chars()
                .filter(|c| !c.is_control())
                .collect();
            if !typed.is_empty() {
                let name = |name: &mut TextField| name.insert_str(&typed);
                shell.edit_new_bot(cx, name, |note| note.insert_str(&typed));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tried(chief: bool) -> NewBotTry {
        let (name, note) = ("Penny".to_string(), "Filing".to_string());
        NewBotTry { device: "d_1".into(), name, note, chief, client_id: "b_1".into() }
    }

    #[test]
    fn the_first_bot_of_a_host_starts_as_chief_and_a_later_one_can_be_it() {
        let open = |offers, bots| {
            let (chief, first) = opens_with(None, offers, bots);
            assert_eq!(first.chief, chief == Some(true));
            (chief, first.name)
        };
        assert_eq!(open(true, 0), (Some(true), "Chief".to_string()));
        assert_eq!(open(true, 3), (Some(false), String::new()));
        assert_eq!(open(false, 0), (None, String::new()));
    }

    #[test]
    fn a_try_again_is_the_same_one_whatever_the_host_offers_by_now() {
        let (chief, again) = opens_with(Some(tried(true)), false, 1);
        assert_eq!((chief, again.client_id.as_str()), (Some(true), "b_1"));
        assert_eq!(opens_with(Some(tried(false)), true, 0).0, Some(false));
        assert_eq!(opens_with(Some(tried(false)), false, 0).0, None);
    }

    #[test]
    fn ticking_chief_names_it_and_leaves_a_typed_name() {
        assert_eq!(name_with(true, " "), Some("Chief"));
        assert_eq!(name_with(true, "Boss"), None);
        assert_eq!(name_with(false, "Chief"), Some(""));
        assert_eq!(name_with(false, "Boss"), None);
    }
}
