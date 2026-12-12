//! Add-bot-host dialog: the host's address and a one-time code from `codescope-bots ctl pair`;
//! CodeScope pairs as a device of its own and keeps the token (`docs/bots/host-api.md` §2).

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use codescope_bots_proto::api::pairing_code;
use codescope_core::Theme;
use codescope_core::bot_hosts::{self, BotHost, BotHosts, HostError};
use gpui::{
    AppContext as _, Context, FocusHandle, InteractiveElement, IntoElement, KeyDownEvent,
    MouseButton, MouseDownEvent, ParentElement, SharedString, Styled, Window, anchored, deferred,
    div, point, px,
};

use crate::app::{AppShell, ToastKind};
use crate::text_field::{TextField, focused_caret_style, render_input_content};
use crate::theme;

static NEXT_PAIRING: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PairField {
    Address,
    Code,
}

pub struct AddBotHostDialogState {
    pub focus_handle: FocusHandle,
    pub address: TextField,
    pub code: TextField,
    pub focused: PairField,
    pub error: Option<String>,
    /// The pairing in flight; a result for another belongs to a dialog that was closed.
    pub pairing: Option<u64>,
    /// The host id of the row *Pair again* started from, which the new pairing replaces.
    pub replaces: Option<String>,
}

impl AddBotHostDialogState {
    fn field_mut(&mut self) -> &mut TextField {
        match self.focused {
            PairField::Address => &mut self.address,
            PairField::Code => &mut self.code,
        }
    }
}

impl AppShell {
    /// Open the dialog; for *Pair again*, with the address of `again` filled in and its row to
    /// replace.
    pub fn open_add_bot_host_dialog(
        &mut self,
        again: Option<&BotHost>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.add_bot_host_dialog.is_some() {
            return;
        }
        let focus_handle = cx.focus_handle();
        focus_handle.focus(window);
        // gpui hands the focus to the root's `track_focus` on the click that opened this.
        window.prevent_default();
        let focused = if again.is_some() { PairField::Code } else { PairField::Address };
        let (address, replaces) = match again {
            Some(again) => (TextField::with_text(again.url.clone()), Some(again.host_id.clone())),
            None => (TextField::new(), None),
        };
        self.add_bot_host_dialog = Some(AddBotHostDialogState {
            focus_handle,
            address,
            code: TextField::new(),
            focused,
            error: None,
            pairing: None,
            replaces,
        });
        cx.notify();
    }

    pub fn cancel_add_bot_host_dialog(&mut self, cx: &mut Context<Self>) {
        if self.add_bot_host_dialog.take().is_some() {
            cx.notify();
        }
    }

    pub fn submit_add_bot_host_dialog(&mut self, cx: &mut Context<Self>) {
        let device = crate::bot_hosts::device_name(self.paths_ref());
        let kept = BotHosts::load_from(&self.paths_ref().bot_hosts_file());
        let Some(state) = self.add_bot_host_dialog.as_mut() else {
            return;
        };
        if state.pairing.is_some() {
            return;
        }
        if let Err(err) = kept {
            state.error =
                Some(format!("CodeScope pairs nothing while it can't read its bot hosts: {err:#}"));
            cx.notify();
            return;
        }
        let url = match bot_hosts::host_url(state.address.text()) {
            Ok(url) => url,
            Err(err) => {
                state.error = Some(err);
                state.focused = PairField::Address;
                cx.notify();
                return;
            }
        };
        let Some(code) = pairing_code(state.code.text()) else {
            state.error = Some(
                "A pairing code is the nine letters and digits codescope-bots ctl pair printed, \
                 such as 7KQ-4HX-29P."
                    .to_string(),
            );
            state.focused = PairField::Code;
            cx.notify();
            return;
        };
        let pairing = NEXT_PAIRING.fetch_add(1, Ordering::Relaxed);
        let replaces = state.replaces.clone();
        state.pairing = Some(pairing);
        state.error = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let paired = cx
                .background_spawn(async move {
                    bot_hosts::pair(&url, &code, &device, env!("CARGO_PKG_VERSION"))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.finish_add_bot_host(pairing, replaces, paired, cx)
            });
        })
        .detach();
    }

    fn finish_add_bot_host(
        &mut self,
        pairing: u64,
        replaces: Option<String>,
        paired: Result<BotHost, HostError>,
        cx: &mut Context<Self>,
    ) {
        let open = self
            .add_bot_host_dialog
            .as_mut()
            .filter(|state| state.pairing == Some(pairing));
        let open = match open {
            Some(state) => {
                state.pairing = None;
                true
            }
            None => false,
        };
        let failed = match paired {
            Ok(host) => {
                let name = host.host_name.clone();
                match (self.keep_bot_host(host, replaces.as_deref(), cx), open) {
                    (Ok(()), true) => {
                        self.add_bot_host_dialog = None;
                        None
                    }
                    (Ok(()), false) => {
                        self.push_toast(ToastKind::Ok, format!("Paired with {name}"), None, cx);
                        None
                    }
                    (Err(err), true) => Some(err),
                    (Err(err), false) => {
                        let title = format!("Couldn't keep the pairing with {name}");
                        self.push_toast(ToastKind::Err, title, Some(err.into()), cx);
                        None
                    }
                }
            }
            Err(err) => open.then(|| err.to_string()),
        };
        if let Some(err) = failed
            && let Some(state) = self.add_bot_host_dialog.as_mut()
        {
            state.error = Some(err);
        }
        cx.notify();
    }

    fn edit_add_bot_host(
        &mut self,
        cx: &mut Context<Self>,
        edit: impl FnOnce(&mut TextField) -> bool,
    ) {
        let Some(state) = self.add_bot_host_dialog.as_mut() else {
            return;
        };
        if state.pairing.is_some() || !edit(state.field_mut()) {
            return;
        }
        state.error = None;
        self.wake_text_blink(cx);
        cx.notify();
    }

    fn focus_add_bot_host_field(&mut self, field: PairField, cx: &mut Context<Self>) {
        if let Some(state) = self.add_bot_host_dialog.as_mut()
            && state.focused != field
        {
            state.focused = field;
            self.wake_text_blink(cx);
            cx.notify();
        }
    }

    pub fn render_add_bot_host_dialog(
        &self,
        window: &mut Window,
        theme: &Arc<Theme>,
        cx: &mut Context<Self>,
    ) -> Option<gpui::AnyElement> {
        let state = self.add_bot_host_dialog.as_ref()?;
        let viewport = window.viewport_size();

        let divider = theme::divider(theme);
        let ink = theme::ink(theme);
        let ink_dim = theme::ink_dim(theme);
        let ink_ghost = theme::ink_ghost(theme);
        let frost = theme::frost_10(theme);
        let accent = theme::accent(theme);
        let canvas = theme::canvas(theme);
        let can_submit = state.pairing.is_none()
            && !state.address.text().trim().is_empty()
            && !state.code.text().trim().is_empty();

        let header = div()
            .flex()
            .flex_col()
            .gap_1()
            .px_5()
            .pt_5()
            .child(div().text_size(px(11.0)).text_color(accent).child("BOTS"))
            .child(div().text_size(px(20.0)).text_color(ink).child("Add bot host"))
            .child(
                div()
                    .text_size(px(12.0))
                    .text_color(theme::ink_muted(theme))
                    .child(
                        "On the host, run codescope-bots ctl pair. Type the address CodeScope \
                         reaches the host's API on and the code it printed; the code works once, \
                         for ten minutes.",
                    ),
            );

        let input = |id: &'static str,
                     field: PairField,
                     text: &TextField,
                     placeholder: &'static str| {
            let focused = state.focused == field;
            let mut style = focused_caret_style(theme, self.text_blink_phase);
            style.show_caret = focused && self.text_blink_phase;
            if focused {
                style = style.typing(&state.focus_handle);
            }
            div()
                .id(id)
                .px_3()
                .h(px(34.0))
                .bg(canvas)
                .border_1()
                .border_color(if focused { accent } else { divider })
                .rounded(px(6.0))
                .text_size(px(13.0))
                .font(theme::font_mono())
                .flex()
                .items_center()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                        cx.stop_propagation();
                        this.focus_add_bot_host_field(field, cx);
                        if let Some(state) = this.add_bot_host_dialog.as_mut() {
                            let text = state.field_mut();
                            if let Some(index) = text.index_for_window_point(event.position) {
                                text.set_caret(index);
                                this.wake_text_blink(cx);
                                cx.notify();
                            }
                        }
                    }),
                )
                .child(render_input_content(text, SharedString::from(placeholder), style))
        };
        let label = |text: &'static str| {
            div().text_size(px(11.0)).text_color(ink_ghost).child(text)
        };

        let body = div()
            .px_5()
            .flex()
            .flex_col()
            .gap_1()
            .child(label("Address"))
            .child(input(
                "add-bot-host-address",
                PairField::Address,
                &state.address,
                "https://bots.example.com  or  127.0.0.1:7341",
            ))
            .child(div().h(px(6.0)))
            .child(label("Pairing code"))
            .child(input("add-bot-host-code", PairField::Code, &state.code, "7KQ-4HX-29P"));

        let message: Option<(SharedString, gpui::Hsla)> =
            match (&state.error, state.pairing.is_some()) {
                (_, true) => Some(("Pairing…".into(), ink_dim)),
                (Some(err), false) => Some((err.clone().into(), theme::danger())),
                (None, false) => None,
            };

        let cancel_btn = div()
            .id("add-bot-host-cancel")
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
                    this.cancel_add_bot_host_dialog(cx);
                }),
            )
            .child("Cancel");

        let mut pair_btn = div()
            .id("add-bot-host-ok")
            .px_4()
            .py_2()
            .text_size(px(13.0))
            .text_color(if can_submit { canvas } else { ink_ghost })
            .bg(if can_submit { accent } else { divider })
            .rounded(px(6.0));
        if can_submit {
            pair_btn = pair_btn.cursor_pointer().on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    cx.stop_propagation();
                    this.submit_add_bot_host_dialog(cx);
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
            .key_context("AddBotHostDialog")
            .on_key_down(cx.listener(handle_key_down))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|_, _, _, cx| cx.stop_propagation()),
            )
            .child(header)
            .child(body)
            .children(message.map(|(text, color)| {
                div()
                    .px_5()
                    .text_size(px(12.0))
                    .text_color(color)
                    .child(text)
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
                    .child(pair_btn.child("Pair")),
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
                cx.listener(|this, _, _, cx| this.cancel_add_bot_host_dialog(cx)),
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
            shell.edit_add_bot_host(cx, |field| field.insert_str(text.trim()));
        }
        return;
    }
    match keystroke.key.as_str() {
        "escape" => shell.cancel_add_bot_host_dialog(cx),
        "enter" => shell.submit_add_bot_host_dialog(cx),
        "tab" => {
            let next = match shell.add_bot_host_dialog.as_ref().map(|state| state.focused) {
                Some(PairField::Address) => PairField::Code,
                _ => PairField::Address,
            };
            shell.focus_add_bot_host_field(next, cx);
        }
        "backspace" => shell.edit_add_bot_host(cx, TextField::backspace),
        "delete" => shell.edit_add_bot_host(cx, TextField::delete_forward),
        "left" => shell.edit_add_bot_host(cx, TextField::move_left),
        "right" => shell.edit_add_bot_host(cx, TextField::move_right),
        "home" => shell.edit_add_bot_host(cx, TextField::move_home),
        "end" => shell.edit_add_bot_host(cx, TextField::move_end),
        _ => {
            let typed: String = keystroke
                .key_char
                .as_deref()
                .unwrap_or_default()
                .chars()
                .filter(|c| !c.is_control() && !c.is_whitespace())
                .collect();
            if !typed.is_empty() {
                shell.edit_add_bot_host(cx, |field| field.insert_str(&typed));
            }
        }
    }
}
