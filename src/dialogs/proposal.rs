//! The proposal dialog, in one of two modes: the PIN an `irreversible` approval needs, or the
//! owner's edit of a proposal's input, which the host makes a new proposal with its own hash
//! (`docs/bots/host-api.md` §3, `POST /v1/asks/{ask}/revise`).

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use codescope_core::Theme;
use codescope_core::bot_hosts::{self, Approval};
use gpui::{
    AppContext as _, Context, FocusHandle, InteractiveElement, IntoElement, KeyDownEvent,
    MouseButton, MouseDownEvent, ParentElement, SharedString, Styled, Window, anchored, deferred,
    div, point, px,
};

use crate::app::AppShell;
use crate::proposal::{InputField, ProposalView, input_fields, input_from};
use crate::text_field::{TextField, focused_caret_style, render_input_content};
use crate::theme;

static NEXT_REVISION: AtomicU64 = AtomicU64::new(1);

/// How many digits a PIN from `ctl pair --pin` has.
const PIN_DIGITS: usize = 6;

pub enum ProposalMode {
    /// Approving option `key` of an `irreversible` proposal, whose `hash` was shown.
    Pin { key: String, hash: String, pin: TextField },
    /// Editing the proposal's input, field by field.
    Edit { fields: Vec<InputField>, texts: Vec<TextField> },
}

pub struct ProposalDialogState {
    pub focus_handle: FocusHandle,
    /// The host followed, as [`crate::bots`] numbers it.
    pub follow: u64,
    pub ask: String,
    /// `p_2 · docker.restart`, and the command, for the header.
    pub title: String,
    /// None for a proposal that sends a message or posts a text, which has no command.
    pub command: Option<String>,
    pub mode: ProposalMode,
    /// The field typed into: the PIN, or the edit's field at this index.
    pub focused: usize,
    pub error: Option<String>,
    /// The revision in flight; a result for another belongs to a dialog that was closed.
    pub sending: Option<u64>,
}

impl ProposalDialogState {
    fn field_mut(&mut self) -> Option<&mut TextField> {
        match &mut self.mode {
            ProposalMode::Pin { pin, .. } => Some(pin),
            ProposalMode::Edit { texts, .. } => texts.get_mut(self.focused),
        }
    }

    fn fields(&self) -> usize {
        match &self.mode {
            ProposalMode::Pin { .. } => 1,
            ProposalMode::Edit { texts, .. } => texts.len(),
        }
    }
}

impl AppShell {
    fn open_proposal_dialog(
        &mut self,
        state: impl FnOnce(FocusHandle) -> ProposalDialogState,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.proposal_dialog.is_some() {
            return;
        }
        let focus_handle = cx.focus_handle();
        focus_handle.focus(window);
        // gpui hands the focus to the root's `track_focus` on the click that opened this.
        window.prevent_default();
        self.proposal_dialog = Some(state(focus_handle));
        cx.notify();
    }

    /// Asks for the PIN before option `key` of ask `ask` approves the `irreversible` proposal
    /// shown with `hash`.
    pub(crate) fn open_pin_dialog(
        &mut self,
        follow: u64,
        ask: String,
        key: String,
        hash: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let shown = self.bots.live(follow).and_then(|live| live.proposal(&ask));
        let Some(shown) = shown.filter(|shown| shown.hash == hash) else {
            return;
        };
        self.open_proposal_dialog(
            |focus_handle| ProposalDialogState {
                focus_handle,
                follow,
                ask,
                title: format!("{} · {}", shown.id, shown.action),
                command: shown.command_shown().then(|| shown.command.clone()),
                mode: ProposalMode::Pin { key, hash, pin: TextField::new() },
                focused: 0,
                error: None,
                sending: None,
            },
            window,
            cx,
        );
    }

    /// Opens the edit of proposal `shown` on ask `ask`, its input as text.
    pub(crate) fn open_edit_dialog(
        &mut self,
        follow: u64,
        ask: String,
        shown: &ProposalView,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let fields = input_fields(&shown.input);
        let texts = fields.iter().map(|field| TextField::with_text(field.text.clone())).collect();
        self.open_proposal_dialog(
            |focus_handle| ProposalDialogState {
                focus_handle,
                follow,
                ask,
                title: format!("{} · {}", shown.id, shown.action),
                command: shown.command_shown().then(|| shown.command.clone()),
                mode: ProposalMode::Edit { fields, texts },
                focused: 0,
                error: None,
                sending: None,
            },
            window,
            cx,
        );
    }

    pub fn cancel_proposal_dialog(&mut self, cx: &mut Context<Self>) {
        if self.proposal_dialog.take().is_some() {
            cx.notify();
        }
    }

    pub fn submit_proposal_dialog(&mut self, cx: &mut Context<Self>) {
        let Some(state) = self.proposal_dialog.as_mut() else {
            return;
        };
        if state.sending.is_some() {
            return;
        }
        match &state.mode {
            ProposalMode::Pin { key, hash, pin } => {
                let typed = pin.text().to_string();
                if typed.len() != PIN_DIGITS || !typed.bytes().all(|b| b.is_ascii_digit()) {
                    state.error = Some(
                        "The PIN is the six digits codescope-bots ctl pair --pin printed."
                            .to_string(),
                    );
                    cx.notify();
                    return;
                }
                let approval = Approval { hash: hash.clone(), pin: Some(typed) };
                let (follow, ask, key) = (state.follow, state.ask.clone(), key.clone());
                self.proposal_dialog = None;
                // Where the answer stands shows on the ask, as for any other answer.
                self.answer_ask(follow, ask, key, Some(approval), cx);
                cx.notify();
            }
            ProposalMode::Edit { fields, texts } => {
                let edited: Vec<InputField> = fields
                    .iter()
                    .zip(texts)
                    .map(|(field, text)| {
                        let mut field = field.clone();
                        field.text = text.text().to_string();
                        field
                    })
                    .collect();
                let input = match input_from(&edited) {
                    Ok(input) => input,
                    Err(why) => {
                        state.error = Some(why);
                        cx.notify();
                        return;
                    }
                };
                let Some(host) = self.bots.live(state.follow).map(|live| live.host.clone()) else {
                    state.error = Some("CodeScope no longer follows this host.".to_string());
                    cx.notify();
                    return;
                };
                let revision = NEXT_REVISION.fetch_add(1, Ordering::Relaxed);
                let (follow, ask) = (state.follow, state.ask.clone());
                state.sending = Some(revision);
                state.error = None;
                cx.notify();
                cx.spawn(async move |this, cx| {
                    let revised = cx
                        .background_spawn(async move {
                            bot_hosts::revise(&host, env!("CARGO_PKG_VERSION"), &ask, &input)
                        })
                        .await;
                    let _ = this.update(cx, |this, cx| {
                        let open = this
                            .proposal_dialog
                            .as_mut()
                            .filter(|state| state.sending == Some(revision));
                        match (revised, open) {
                            (Ok(_), Some(_)) => this.proposal_dialog = None,
                            (Err(err), Some(state)) => {
                                state.sending = None;
                                state.error = Some(err.to_string());
                            }
                            (_, None) => {}
                        }
                        this.read_lists(follow, cx);
                        cx.notify();
                    });
                })
                .detach();
            }
        }
    }

    fn edit_proposal_field(
        &mut self,
        cx: &mut Context<Self>,
        edit: impl FnOnce(&mut TextField) -> bool,
    ) {
        let Some(state) = self.proposal_dialog.as_mut() else {
            return;
        };
        if state.sending.is_some() {
            return;
        }
        let Some(field) = state.field_mut() else {
            return;
        };
        if !edit(field) {
            return;
        }
        state.error = None;
        self.wake_text_blink(cx);
        cx.notify();
    }

    fn focus_proposal_field(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(state) = self.proposal_dialog.as_mut()
            && state.focused != index
            && index < state.fields()
        {
            state.focused = index;
            self.wake_text_blink(cx);
            cx.notify();
        }
    }

    pub fn render_proposal_dialog(
        &self,
        window: &mut Window,
        theme: &Arc<Theme>,
        cx: &mut Context<Self>,
    ) -> Option<gpui::AnyElement> {
        let state = self.proposal_dialog.as_ref()?;
        let viewport = window.viewport_size();

        let divider = theme::divider(theme);
        let ink = theme::ink(theme);
        let ink_dim = theme::ink_dim(theme);
        let ink_ghost = theme::ink_ghost(theme);
        let frost = theme::frost_10(theme);
        let accent = theme::accent(theme);
        let canvas = theme::canvas(theme);
        let can_submit = state.sending.is_none();
        let pinning = matches!(state.mode, ProposalMode::Pin { .. });

        let (eyebrow, heading, hint, ok) = if pinning {
            (
                "APPROVE",
                "Your PIN",
                "This action is irreversible. Type the six digits codescope-bots ctl pair --pin \
                 printed for this device; five wrong in a row and it approves nothing \
                 irreversible until it is paired again.",
                "Approve",
            )
        } else {
            (
                "EDIT",
                "Edit the proposal",
                "The host checks the edit as it checked the bot's, and puts a new proposal with \
                 its own hash on the ask; the old one can no longer be approved.",
                "Propose the edit",
            )
        };
        let header = div()
            .flex()
            .flex_col()
            .gap_1()
            .px_5()
            .pt_5()
            .child(div().text_size(px(11.0)).text_color(accent).child(eyebrow))
            .child(div().text_size(px(20.0)).text_color(ink).child(heading))
            .child(
                div()
                    .text_size(px(12.0))
                    .font(theme::font_mono())
                    .text_color(ink_dim)
                    .child(SharedString::from(match &state.command {
                        Some(command) => format!("{}  $ {command}", state.title),
                        None => state.title.clone(),
                    })),
            )
            .child(div().text_size(px(12.0)).text_color(theme::ink_muted(theme)).child(hint));

        let input = |index: usize, text: &TextField, masked: bool| {
            let focused = state.focused == index;
            let mut style = focused_caret_style(theme, self.text_blink_phase);
            style.show_caret = focused && self.text_blink_phase;
            if focused {
                style = style.typing(&state.focus_handle);
            }
            let dots;
            let shown = if masked {
                // A PIN is digits, one byte each: the caret keeps its place among the dots.
                let mut masked = TextField::with_text("•".repeat(text.text().chars().count()));
                masked.set_caret(text.caret() * '•'.len_utf8());
                dots = masked;
                &dots
            } else {
                text
            };
            div()
                .id(SharedString::from(format!("proposal-field-{index}")))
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
                        this.focus_proposal_field(index, cx);
                        if !masked
                            && let Some(text) =
                                this.proposal_dialog.as_mut().and_then(|s| s.field_mut())
                            && let Some(at) = text.index_for_window_point(event.position)
                        {
                            text.set_caret(at);
                            this.wake_text_blink(cx);
                            cx.notify();
                        }
                    }),
                )
                .child(render_input_content(shown, SharedString::from(""), style))
        };
        let label = |text: String| div().text_size(px(11.0)).text_color(ink_ghost).child(text);

        let mut body = div().px_5().flex().flex_col().gap_1();
        match &state.mode {
            ProposalMode::Pin { pin, .. } => {
                body = body.child(label("PIN".to_string())).child(input(0, pin, true));
            }
            ProposalMode::Edit { fields, texts } => {
                for (index, (field, text)) in fields.iter().zip(texts).enumerate() {
                    body = body.child(label(field.key.clone())).child(input(index, text, false));
                }
                if fields.is_empty() {
                    body = body.child(label("This action takes no input to edit.".to_string()));
                }
            }
        }

        let message: Option<(SharedString, gpui::Hsla)> =
            match (&state.error, state.sending.is_some()) {
                (_, true) => Some(("Proposing the edit…".into(), ink_dim)),
                (Some(err), false) => Some((err.clone().into(), theme::danger())),
                (None, false) => None,
            };

        let cancel_btn = div()
            .id("proposal-cancel")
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
                    this.cancel_proposal_dialog(cx);
                }),
            )
            .child("Cancel");

        let mut ok_btn = div()
            .id("proposal-ok")
            .px_4()
            .py_2()
            .text_size(px(13.0))
            .text_color(if can_submit { canvas } else { ink_ghost })
            .bg(if can_submit { accent } else { divider })
            .rounded(px(6.0));
        if can_submit {
            ok_btn = ok_btn.cursor_pointer().on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    cx.stop_propagation();
                    this.submit_proposal_dialog(cx);
                }),
            );
        }

        let card = div()
            .flex()
            .flex_col()
            .gap_3()
            .w(px(560.0))
            .bg(theme::elevated(theme))
            .border_1()
            .border_color(divider)
            .rounded_lg()
            .shadow_lg()
            .pb_2()
            .track_focus(&state.focus_handle)
            .key_context("ProposalDialog")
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
                    .child(ok_btn.child(ok)),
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
                cx.listener(|this, _, _, cx| this.cancel_proposal_dialog(cx)),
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
    let pinning =
        matches!(shell.proposal_dialog.as_ref().map(|s| &s.mode), Some(ProposalMode::Pin { .. }));
    // A PIN takes digits only, at most six.
    let keep = move |typed: &str, field: &TextField| -> String {
        if !pinning {
            return typed.to_string();
        }
        let room = PIN_DIGITS.saturating_sub(field.text().len());
        typed.chars().filter(char::is_ascii_digit).take(room).collect()
    };
    let keystroke = &event.keystroke;
    if crate::text_field::is_paste_chord(keystroke) {
        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
            let line = text.lines().next().unwrap_or_default().to_string();
            shell.edit_proposal_field(cx, |field| {
                let kept = keep(line.trim_end(), field);
                field.insert_str(&kept)
            });
        }
        return;
    }
    match keystroke.key.as_str() {
        "escape" => shell.cancel_proposal_dialog(cx),
        "enter" => shell.submit_proposal_dialog(cx),
        "tab" => {
            if let Some(state) = shell.proposal_dialog.as_ref() {
                let next = (state.focused + 1) % state.fields().max(1);
                shell.focus_proposal_field(next, cx);
            }
        }
        "backspace" => shell.edit_proposal_field(cx, TextField::backspace),
        "delete" => shell.edit_proposal_field(cx, TextField::delete_forward),
        "left" => shell.edit_proposal_field(cx, TextField::move_left),
        "right" => shell.edit_proposal_field(cx, TextField::move_right),
        "home" => shell.edit_proposal_field(cx, TextField::move_home),
        "end" => shell.edit_proposal_field(cx, TextField::move_end),
        _ => {
            let typed: String = keystroke
                .key_char
                .as_deref()
                .unwrap_or_default()
                .chars()
                .filter(|c| !c.is_control())
                .collect();
            if !typed.is_empty() {
                shell.edit_proposal_field(cx, |field| {
                    let kept = keep(&typed, field);
                    !kept.is_empty() && field.insert_str(&kept)
                });
            }
        }
    }
}
