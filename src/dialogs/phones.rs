//! The phones of a bot host: which are signed in, signing one out, and *Pair a phone* with a QR
//! code that the phone's camera opens the host's page by (`docs/bots/phone.md` §3).

use std::sync::Arc;
use std::time::{Duration, Instant};

use codescope_bots_proto::api::{PhoneCode, PhoneView, Scope};
use codescope_core::Theme;
use codescope_core::bot_hosts::{self, BotHost, HostError};
use gpui::{
    AnyElement, AppContext as _, Bounds, ClipboardItem, Context, FocusHandle, Hsla,
    InteractiveElement, IntoElement, KeyDownEvent, MouseButton, MouseDownEvent, ParentElement,
    Pixels, SharedString, StatefulInteractiveElement, Styled, Window, anchored, deferred, div,
    fill, point, px, size,
};
use qrcodegen::{QrCode, QrCodeEcc};

use crate::app::{AppShell, ToastKind};
use crate::dialogs::confirm::ConfirmSpec;
use crate::text_field::{TextField, focused_caret_style, render_input_content};
use crate::theme;

/// How long a link works, as the host has it.
const LINK_FOR: Duration = Duration::from_secs(10 * 60);
/// How often the list is read again while a link is on show.
const LOOK_AGAIN: Duration = Duration::from_secs(2);
/// The light edge a camera needs around a QR code, in modules.
const QUIET: i32 = 4;
/// The side of one module, in pixels.
const MODULE: f32 = 6.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PhoneField {
    Name,
    Pin,
}

/// What the dialog shows under its title.
enum PhonesMode {
    List,
    /// The name of the phone to pair, and this device's PIN.
    Ask { name: TextField, pin: TextField, focused: PhoneField },
    /// The link, until a phone that is not in `before` used it. `until` counts from when the link
    /// came, not from the host's `expires_at`: two machines' clocks differ.
    Link { link: SharedString, qr: Arc<QrCode>, until: Instant, before: Vec<String> },
}

/// Which answers to a read of the list still count: they can come in another order than they were
/// asked for, and what the dialog did since can make one old.
#[derive(Default)]
struct Reads {
    asked: u64,
    settled: u64,
}

impl Reads {
    /// The number of a read that starts now.
    fn ask(&mut self) -> u64 {
        self.asked += 1;
        self.asked
    }

    /// Whether the answer to `read` counts. It makes every earlier read old.
    fn answer(&mut self, read: u64) -> bool {
        let counts = read > self.settled;
        self.settled = self.settled.max(read);
        counts
    }

    /// Makes every read that runs old.
    fn drop_running(&mut self) {
        self.settled = self.asked;
    }
}

pub struct PhonesDialogState {
    focus_handle: FocusHandle,
    host: BotHost,
    /// The phones as last read; none before the first answer.
    phones: Option<Vec<PhoneView>>,
    mode: PhonesMode,
    /// A request for a link runs.
    busy: bool,
    error: Option<String>,
    reads: Reads,
    /// Tells this dialog from one that was closed: an answer for another lands nowhere.
    number: u64,
    /// The try at pairing a phone that is on, so that one that was left neither shows its link nor
    /// keeps looking for its phone.
    attempt: u64,
}

impl PhonesDialogState {
    /// Whether someone can type in it.
    pub fn takes_text(&self) -> bool {
        matches!(self.mode, PhonesMode::Ask { .. })
    }

    /// Goes to `mode`, and leaves what ran for the mode before it.
    fn turn_to(&mut self, mode: PhonesMode) {
        self.mode = mode;
        self.error = None;
        self.busy = false;
        self.attempt += 1;
        self.reads.drop_running();
    }

    fn field_mut(&mut self) -> Option<&mut TextField> {
        match &mut self.mode {
            PhonesMode::Ask { name, focused: PhoneField::Name, .. } => Some(name),
            PhonesMode::Ask { pin, focused: PhoneField::Pin, .. } => Some(pin),
            _ => None,
        }
    }
}

/// What a row says under the phone's name.
fn facts(phone: &PhoneView) -> String {
    let day = |at: &str| at.get(..10).unwrap_or(at).to_string();
    let mut facts = Vec::new();
    if !phone.platform.is_empty() {
        facts.push(phone.platform.clone());
    }
    facts.push(format!("paired {}", day(&phone.paired_at)));
    if let Some(used) = &phone.last_used_at {
        facts.push(format!("last used {}", day(used)));
    }
    facts.join(" · ")
}

/// What a list, asked for at `asked`, says of a link that works until `until`.
#[derive(Debug, PartialEq, Eq)]
enum LinkNews {
    Waits,
    Paired(String),
    Expired,
}

fn news(phones: &[PhoneView], before: &[String], asked: Instant, until: Instant) -> LinkNews {
    match phones.iter().find(|phone| !before.contains(&phone.id)) {
        Some(phone) => LinkNews::Paired(phone.name.clone()),
        // Only a list from after the end shows that no phone came at the last moment.
        None if asked >= until => LinkNews::Expired,
        None => LinkNews::Waits,
    }
}

/// The link's two halves, for someone who types them: the page's address and the code. None for
/// what is no link to pair a phone by, so that the dialog never has a camera open anything else.
/// As on the host, plain http does for localhost only.
fn typed(link: &str) -> Option<(&str, &str)> {
    let (page, code) = link.split_once("/#pair=")?;
    let local = |at: &&str| at.split(':').next() == Some("localhost");
    let address = page
        .strip_prefix("https://")
        .or_else(|| page.strip_prefix("http://").filter(local))?;
    let in_address = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b':');
    let in_code = |b: u8| b.is_ascii_alphanumeric() || b == b'-';
    let fits = !address.is_empty()
        && !code.is_empty()
        && address.bytes().all(in_address)
        && code.bytes().all(in_code);
    fits.then_some((page, code))
}

/// The QR code with its light edge, dark on white in every theme: a camera reads it the other way
/// round badly.
fn qr_element(qr: Arc<QrCode>) -> impl IntoElement {
    let side = px((qr.size() + 2 * QUIET) as f32 * MODULE);
    let paint = move |bounds: Bounds<Pixels>, (), window: &mut Window, _: &mut gpui::App| {
        // On whole pixels of the screen, or thin lines show between the modules.
        let scale = window.scale_factor();
        let snap = |at: Pixels| (f32::from(at) * scale).round() / scale;
        let module = (MODULE * scale).floor() / scale;
        window.paint_quad(fill(bounds, gpui::white()));
        let edge = (f32::from(bounds.size.width) - module * qr.size() as f32) / 2.0;
        let (left, top) = (snap(bounds.left() + px(edge)), snap(bounds.top() + px(edge)));
        for y in 0..qr.size() {
            for (from, to) in runs(&qr, y) {
                let at = point(px(left + from as f32 * module), px(top + y as f32 * module));
                let run = size(px((to - from) as f32 * module), px(module));
                window.paint_quad(fill(Bounds::new(at, run), gpui::black()));
            }
        }
    };
    gpui::canvas(|_, _, _| (), paint).flex_shrink_0().size(side)
}

/// The dark runs of row `y`, as the module each starts at and the one after it.
fn runs(qr: &QrCode, y: i32) -> Vec<(i32, i32)> {
    let mut runs: Vec<(i32, i32)> = Vec::new();
    for x in (0..qr.size()).filter(|x| qr.get_module(*x, y)) {
        match runs.last_mut() {
            Some(run) if run.1 == x => run.1 = x + 1,
            _ => runs.push((x, x + 1)),
        }
    }
    runs
}

impl AppShell {
    pub(crate) fn open_phones_dialog(
        &mut self,
        host: BotHost,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.phones_dialog.is_some() {
            return;
        }
        let focus_handle = cx.focus_handle();
        focus_handle.focus(window);
        // gpui hands the focus to the root's `track_focus` on the click that opened this.
        window.prevent_default();
        self.phones_dialogs += 1;
        let number = self.phones_dialogs;
        self.phones_dialog = Some(PhonesDialogState {
            focus_handle,
            host,
            phones: None,
            mode: PhonesMode::List,
            busy: false,
            error: None,
            reads: Reads::default(),
            number,
            attempt: 0,
        });
        self.read_phones(cx);
        cx.notify();
    }

    fn close_phones_dialog(&mut self, cx: &mut Context<Self>) {
        if self.phones_dialog.take().is_some() {
            cx.notify();
        }
    }

    /// The open dialog, when it is still the one with `number`.
    fn phones_dialog_of(&mut self, number: u64) -> Option<&mut PhonesDialogState> {
        self.phones_dialog.as_mut().filter(|state| state.number == number)
    }

    fn read_phones(&mut self, cx: &mut Context<Self>) {
        let Some(state) = &mut self.phones_dialog else { return };
        let (host, number, read) = (state.host.clone(), state.number, state.reads.ask());
        let asked = Instant::now();
        cx.spawn(async move |this, cx| {
            let answer = cx
                .background_spawn(async move {
                    bot_hosts::phones(&host, env!("CARGO_PKG_VERSION"))
                })
                .await;
            let read = (number, read, asked);
            let _ = this.update(cx, |this, cx| this.phones_were_read(read, answer, cx));
        })
        .detach();
    }

    fn phones_were_read(
        &mut self,
        (number, read, asked): (u64, u64, Instant),
        answer: Result<Vec<PhoneView>, HostError>,
        cx: &mut Context<Self>,
    ) {
        let Some(state) = self.phones_dialog_of(number) else { return };
        if !state.reads.answer(read) {
            return;
        }
        cx.notify();
        let phones = match answer {
            Ok(phones) => phones,
            Err(err) => {
                // The link is over, whether the host can say who used it or not.
                if matches!(&state.mode, PhonesMode::Link { until, .. } if asked >= *until) {
                    state.turn_to(PhonesMode::List);
                }
                state.error = Some(err.to_string());
                return;
            }
        };
        let news = match &state.mode {
            PhonesMode::Link { before, until, .. } => news(&phones, before, asked, *until),
            _ => LinkNews::Waits,
        };
        state.phones = Some(phones);
        state.error = None;
        match news {
            LinkNews::Waits => {}
            LinkNews::Paired(name) => {
                state.turn_to(PhonesMode::List);
                self.push_toast(ToastKind::Ok, format!("{name} is paired"), None, cx);
            }
            LinkNews::Expired => {
                state.turn_to(PhonesMode::List);
                state.error = Some("That link expired before a phone used it.".to_string());
            }
        }
    }

    fn ask_for_phone(&mut self, cx: &mut Context<Self>) {
        let Some(state) = self.phones_dialog.as_mut() else { return };
        state.turn_to(PhonesMode::Ask {
            name: TextField::new(),
            pin: TextField::new(),
            focused: PhoneField::Name,
        });
        self.wake_text_blink(cx);
        cx.notify();
    }

    fn show_phones(&mut self, cx: &mut Context<Self>) {
        let Some(state) = self.phones_dialog.as_mut() else { return };
        state.turn_to(PhonesMode::List);
        self.read_phones(cx);
        cx.notify();
    }

    fn submit_phones_dialog(&mut self, cx: &mut Context<Self>) {
        let Some(state) = self.phones_dialog.as_mut().filter(|state| !state.busy) else { return };
        let PhonesMode::Ask { name, pin, .. } = &state.mode else { return };
        let (name, pin) = (name.text().trim().to_string(), pin.text().to_string());
        if pin.len() != super::proposal::PIN_DIGITS || !pin.bytes().all(|b| b.is_ascii_digit()) {
            let what = "The PIN is the six digits codescope-bots ctl pair --pin printed.";
            state.error = Some(what.to_string());
            cx.notify();
            return;
        }
        state.busy = true;
        state.error = None;
        let (host, attempt) = (state.host.clone(), (state.number, state.attempt));
        cx.notify();
        cx.spawn(async move |this, cx| {
            let made = cx
                .background_spawn(async move {
                    // Read just before: the phone that comes in after this is the new one.
                    let app = env!("CARGO_PKG_VERSION");
                    let before = bot_hosts::phones(&host, app)?;
                    let name = (!name.is_empty()).then_some(name);
                    Ok((before, bot_hosts::phone_code(&host, app, name, pin)?))
                })
                .await;
            let shown = this.update(cx, |this, cx| this.phone_code_came(attempt, made, cx));
            let Ok(Some(attempt)) = shown else { return };
            loop {
                cx.background_executor().timer(LOOK_AGAIN).await;
                let waits = this.update(cx, |this, cx| this.look_for_phone(attempt, cx));
                if !waits.unwrap_or(false) {
                    return;
                }
            }
        })
        .detach();
    }

    /// Shows the link; the attempt that now waits for its phone.
    fn phone_code_came(
        &mut self,
        (number, attempt): (u64, u64),
        made: Result<(Vec<PhoneView>, PhoneCode), HostError>,
        cx: &mut Context<Self>,
    ) -> Option<(u64, u64)> {
        let state = self.phones_dialog_of(number).filter(|state| state.attempt == attempt)?;
        state.busy = false;
        cx.notify();
        let (before, code) = match made {
            Ok(made) => made,
            Err(err) => {
                state.error = Some(err.to_string());
                return None;
            }
        };
        let qr = typed(&code.link)
            .and_then(|_| QrCode::encode_text(&code.link, QrCodeEcc::Medium).ok());
        let Some(qr) = qr else {
            let what = "The host answered with something else than a link to pair a phone by.";
            state.error = Some(what.to_string());
            return None;
        };
        state.turn_to(PhonesMode::Link {
            link: code.link.into(),
            qr: Arc::new(qr),
            until: Instant::now() + LINK_FOR,
            before: before.into_iter().map(|phone| phone.id).collect(),
        });
        Some((number, state.attempt))
    }

    /// Reads the list again while a link waits for its phone; whether it still does.
    fn look_for_phone(
        &mut self,
        (number, attempt): (u64, u64),
        cx: &mut Context<Self>,
    ) -> bool {
        let waits = self.phones_dialog_of(number).is_some_and(|state| state.attempt == attempt);
        if waits {
            self.read_phones(cx);
        }
        waits
    }

    fn sign_out_phone(&mut self, phone: PhoneView, window: &mut Window, cx: &mut Context<Self>) {
        let Some(state) = &self.phones_dialog else { return };
        let (host, number) = (state.host.clone(), state.number);
        let spec = ConfirmSpec::destructive(
            "Sign this phone out?",
            format!(
                "{} loses {} at once, and its notifications. Pair it again to use it again.",
                phone.name, host.host_name
            ),
        )
        .with_confirm_label("Sign out");
        let answer = self.open_confirm_dialog(spec, window, cx);
        cx.spawn(async move |this, cx| {
            if !answer.await.unwrap_or(false) {
                return;
            }
            let done = cx
                .background_spawn(async move {
                    bot_hosts::sign_out_phone(&host, env!("CARGO_PKG_VERSION"), &phone.id)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                let Some(state) = this.phones_dialog_of(number) else {
                    if let Err(err) = done {
                        let title = "Couldn't sign the phone out";
                        this.push_toast(ToastKind::Err, title, Some(err.to_string().into()), cx);
                    }
                    return;
                };
                match done {
                    Ok(()) => {
                        state.reads.drop_running();
                        this.read_phones(cx);
                    }
                    Err(err) => state.error = Some(err.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn edit_phones_dialog(
        &mut self,
        cx: &mut Context<Self>,
        edit: impl FnOnce(&mut TextField) -> bool,
    ) {
        let Some(state) = self.phones_dialog.as_mut().filter(|state| !state.busy) else { return };
        if !state.field_mut().is_some_and(edit) {
            return;
        }
        state.error = None;
        self.wake_text_blink(cx);
        cx.notify();
    }

    fn focus_phone_field(&mut self, field: PhoneField, cx: &mut Context<Self>) {
        if let Some(state) = self.phones_dialog.as_mut()
            && let PhonesMode::Ask { focused, .. } = &mut state.mode
            && *focused != field
        {
            *focused = field;
            self.wake_text_blink(cx);
            cx.notify();
        }
    }

    pub fn render_phones_dialog(
        &self,
        window: &mut Window,
        theme: &Arc<Theme>,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let state = self.phones_dialog.as_ref()?;
        if self.confirm_dialog.is_none() && !state.focus_handle.is_focused(window) {
            // gpui leaves the focus nowhere when a dialog opened over this one closes.
            state.focus_handle.focus(window);
        }
        let viewport = window.viewport_size();
        let divider = theme::divider(theme);
        let ink = theme::ink(theme);
        let ink_dim = theme::ink_dim(theme);
        let muted = theme::ink_muted(theme);
        let ghost = theme::ink_ghost(theme);
        let canvas = theme::canvas(theme);

        let (title, about) = match &state.mode {
            PhonesMode::List => (
                format!("Phones of {}", state.host.host_name),
                "A phone opens the host's page with its fingerprint: it reads, answers and \
                 approves there."
                    .to_string(),
            ),
            PhonesMode::Ask { .. } => (
                "Pair a phone".to_string(),
                "A phone approves irreversible actions with its fingerprint, so pairing one takes \
                 this device's PIN: the six digits codescope-bots ctl pair --pin printed."
                    .to_string(),
            ),
            PhonesMode::Link { .. } => (
                "Scan this with the phone".to_string(),
                "It works once, for ten minutes. A page behind Tailscale opens only while the \
                 phone has Tailscale on."
                    .to_string(),
            ),
        };
        let header = div()
            .flex()
            .flex_col()
            .gap_1()
            .px_5()
            .pt_5()
            .child(div().text_size(px(11.0)).text_color(theme::accent(theme)).child("BOTS"))
            .child(div().text_size(px(20.0)).text_color(ink).child(title))
            .child(div().text_size(px(12.0)).text_color(muted).child(about));

        let can_pair = state.host.scopes.contains(&Scope::Approve);
        let body = match &state.mode {
            PhonesMode::List => self.render_phone_list(state, theme, cx),
            PhonesMode::Ask { name, pin, focused } => {
                let name = (PhoneField::Name, name, "the phone's own name");
                let pin = (PhoneField::Pin, pin, "six digits");
                let label =
                    |text: &'static str| div().text_size(px(11.0)).text_color(ghost).child(text);
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(label("Name (optional)"))
                    .child(self.render_phone_field(state, *focused, name, theme, cx))
                    .child(div().h(px(6.0)))
                    .child(label("PIN"))
                    .child(self.render_phone_field(state, *focused, pin, theme, cx))
                    .into_any_element()
            }
            PhonesMode::Link { link, qr, .. } => {
                let by_hand = typed(link).map(|(page, code)| {
                    div()
                        .text_size(px(12.0))
                        .text_color(muted)
                        .child(format!("Or open {page} on the phone and type {code}"))
                });
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap_3()
                    .child(qr_element(qr.clone()))
                    .children(by_hand)
                    .child(div().text_size(px(12.0)).text_color(ink_dim).child("Waiting for it…"))
                    .into_any_element()
            }
        };

        let message: Option<(SharedString, Hsla)> = match (&state.error, state.busy) {
            (_, true) => Some(("Asking the host for a link…".into(), ink_dim)),
            (Some(err), false) => Some((err.clone().into(), theme::danger())),
            (None, false) if matches!(state.mode, PhonesMode::List) && !can_pair => Some((
                "Pairing a phone takes a device with approve and a PIN. Pair this CodeScope again \
                 with ctl pair --scopes read,chat,approve --pin."
                    .into(),
                muted,
            )),
            (None, false) => None,
        };

        type Act = fn(&mut AppShell, &mut Context<AppShell>);
        let button = |id: &'static str, label: &'static str, main: bool, act: Act| {
            let frost = theme::frost_10(theme);
            let plain = div()
                .id(id)
                .px_4()
                .py_2()
                .text_size(px(13.0))
                .rounded(px(6.0))
                .cursor_pointer()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        act(this, cx);
                    }),
                )
                .child(label);
            match main {
                true => plain.text_color(canvas).bg(theme::accent(theme)),
                false => plain
                    .text_color(ink_dim)
                    .border_1()
                    .border_color(divider)
                    .hover(move |s| s.bg(frost).text_color(ink)),
            }
        };
        let buttons = match &state.mode {
            PhonesMode::List => vec![
                Some(button("phones-close", "Close", false, Self::close_phones_dialog)),
                can_pair.then(|| button("phones-pair", "Pair a phone", true, Self::ask_for_phone)),
            ],
            PhonesMode::Ask { .. } => vec![
                Some(button("phones-back", "Back", false, Self::show_phones)),
                Some(button("phones-link", "Show the code", true, Self::submit_phones_dialog)),
            ],
            PhonesMode::Link { .. } => vec![
                Some(button("phones-copy", "Copy link", false, Self::copy_phone_link)),
                Some(button("phones-back", "Done", true, Self::show_phones)),
            ],
        };

        let card = div()
            .flex()
            .flex_col()
            .gap_4()
            .w(px(520.0))
            .bg(theme::elevated(theme))
            .border_1()
            .border_color(divider)
            .rounded_lg()
            .shadow_lg()
            .track_focus(&state.focus_handle)
            .key_context("PhonesDialog")
            .on_key_down(cx.listener(handle_key_down))
            .on_mouse_down(MouseButton::Left, cx.listener(|_, _, _, cx| cx.stop_propagation()))
            .child(header)
            .child(div().px_5().child(body))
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
                    .children(buttons.into_iter().flatten()),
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
                cx.listener(|this, _, _, cx| this.close_phones_dialog(cx)),
            )
            .child(card);

        Some(
            deferred(anchored().position(point(px(0.0), px(0.0))).child(backdrop))
                .with_priority(10)
                .into_any_element(),
        )
    }

    fn copy_phone_link(&mut self, cx: &mut Context<Self>) {
        let Some(PhonesMode::Link { link, .. }) = self.phones_dialog.as_ref().map(|s| &s.mode)
        else {
            return;
        };
        cx.write_to_clipboard(ClipboardItem::new_string(link.to_string()));
        self.push_toast(ToastKind::Ok, "Link copied", None, cx);
    }

    fn render_phone_list(
        &self,
        state: &PhonesDialogState,
        theme: &Arc<Theme>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let divider = theme::divider(theme);
        let frost = theme::frost_10(theme);
        let note = |text: &'static str| {
            let ghost = theme::ink_ghost(theme);
            div().text_size(px(12.0)).text_color(ghost).child(text).into_any_element()
        };
        let Some(phones) = &state.phones else {
            return note(if state.error.is_some() { "" } else { "Asking the host…" });
        };
        if phones.is_empty() {
            return note("No phone is paired with this host.");
        }
        let can_sign_out = state.host.scopes.contains(&Scope::Chat);
        let rows = phones.iter().enumerate().map(|(i, phone)| {
            let this_one = phone.clone();
            let about = div()
                .flex_1()
                .min_w(px(0.0))
                .flex()
                .flex_col()
                .gap(px(3.0))
                .child(
                    div()
                        .truncate()
                        .text_size(px(13.0))
                        .text_color(theme::ink(theme))
                        .child(phone.name.clone()),
                )
                .child(
                    div()
                        .truncate()
                        .text_size(px(11.0))
                        .text_color(theme::ink_ghost(theme))
                        .child(facts(phone)),
                );
            let sign_out = div()
                .id(("phones-sign-out", i))
                .flex_shrink_0()
                .px(px(10.0))
                .py(px(6.0))
                .border_1()
                .border_color(divider)
                .rounded(px(6.0))
                .text_size(px(12.0))
                .text_color(theme::danger())
                .cursor_pointer()
                .hover(move |s| s.bg(frost))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        this.sign_out_phone(this_one.clone(), window, cx);
                    }),
                )
                .child("Sign out");
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap_3()
                .p_3()
                .bg(theme::canvas(theme))
                .border_1()
                .border_color(divider)
                .rounded(px(8.0))
                .child(about)
                .children(can_sign_out.then_some(sign_out))
        });
        div()
            .id("phones-list")
            .flex()
            .flex_col()
            .gap_2()
            .max_h(px(320.0))
            .overflow_y_scroll()
            .children(rows)
            .into_any_element()
    }

    fn render_phone_field(
        &self,
        state: &PhonesDialogState,
        focused: PhoneField,
        (field, text, placeholder): (PhoneField, &TextField, &'static str),
        theme: &Arc<Theme>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let has_focus = focused == field;
        let mut style = focused_caret_style(theme, self.text_blink_phase);
        style.show_caret = has_focus && self.text_blink_phase;
        if has_focus {
            style = style.typing(&state.focus_handle);
        }
        let border = if has_focus { theme::accent(theme) } else { theme::divider(theme) };
        div()
            .id(match field {
                PhoneField::Name => "phones-name",
                PhoneField::Pin => "phones-pin",
            })
            .px_3()
            .h(px(34.0))
            .bg(theme::canvas(theme))
            .border_1()
            .border_color(border)
            .rounded(px(6.0))
            .text_size(px(13.0))
            .flex()
            .items_center()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    this.focus_phone_field(field, cx);
                    this.edit_phones_dialog(cx, |text| {
                        let at = text.index_for_window_point(event.position);
                        at.map(|at| text.set_caret(at)).is_some()
                    });
                }),
            )
            .child(render_input_content(text, SharedString::from(placeholder), style))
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
            shell.edit_phones_dialog(cx, |field| field.insert_str(text.trim()));
        }
        return;
    }
    match keystroke.key.as_str() {
        "escape" => shell.close_phones_dialog(cx),
        "enter" => shell.submit_phones_dialog(cx),
        "tab" => {
            let next = match shell.phones_dialog.as_ref().map(|state| &state.mode) {
                Some(PhonesMode::Ask { focused: PhoneField::Name, .. }) => PhoneField::Pin,
                _ => PhoneField::Name,
            };
            shell.focus_phone_field(next, cx);
        }
        "backspace" => shell.edit_phones_dialog(cx, TextField::backspace),
        "delete" => shell.edit_phones_dialog(cx, TextField::delete_forward),
        "left" => shell.edit_phones_dialog(cx, TextField::move_left),
        "right" => shell.edit_phones_dialog(cx, TextField::move_right),
        "home" => shell.edit_phones_dialog(cx, TextField::move_home),
        "end" => shell.edit_phones_dialog(cx, TextField::move_end),
        _ => {
            let typed = keystroke.key_char.as_deref().unwrap_or_default();
            let typed: String = typed.chars().filter(|c| !c.is_control()).collect();
            if !typed.is_empty() {
                shell.edit_phones_dialog(cx, |field| field.insert_str(&typed));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LINK: &str = "https://bots.example.ts.net:8443/#pair=7KQ-4HX-29P";

    #[test]
    fn a_link_falls_apart_into_what_someone_types() {
        let halves = Some(("https://bots.example.ts.net:8443", "7KQ-4HX-29P"));
        assert_eq!(typed(LINK), halves);
        let local = Some(("http://localhost:7343", "7KQ-4HX-29P"));
        assert_eq!(typed("http://localhost:7343/#pair=7KQ-4HX-29P"), local);
        for other in [
            "https://bots.example.ts.net:8443/",
            "http://localhost.example/#pair=7KQ-4HX-29P",
            "http://bots.example.ts.net/#pair=7KQ-4HX-29P",
            "javascript:alert(1)/#pair=7KQ-4HX-29P",
            "https://bots.example.ts.net@other.example/#pair=7KQ-4HX-29P",
            "https://bots.example.ts.net/away/#pair=7KQ-4HX-29P",
            "https://bots.example.ts.net/#pair=7KQ 4HX",
            "https:///#pair=7KQ-4HX-29P",
            "https://bots.example.ts.net/#pair=",
        ] {
            assert_eq!(typed(other), None, "{other}");
        }
    }

    #[test]
    fn the_runs_of_a_row_are_its_dark_modules() {
        let qr = QrCode::encode_text(LINK, QrCodeEcc::Medium).unwrap();
        assert_eq!(runs(&qr, 0)[0], (0, 7), "the corner's top edge");
        for y in 0..qr.size() {
            let mut row = vec![false; qr.size() as usize];
            for (from, to) in runs(&qr, y) {
                row[from as usize..to as usize].fill(true);
            }
            assert!((0..qr.size()).all(|x| row[x as usize] == qr.get_module(x, y)), "row {y}");
        }
    }

    fn pixel(id: &str) -> PhoneView {
        PhoneView {
            id: id.into(),
            name: "Pixel".into(),
            platform: "android".into(),
            paired_at: "2026-12-10T09:30:00Z".into(),
            last_used_at: Some("2026-12-14T21:02:00Z".into()),
        }
    }

    #[test]
    fn an_older_answer_changes_nothing() {
        let mut reads = Reads::default();
        let (first, second) = (reads.ask(), reads.ask());
        assert!(reads.answer(second));
        assert!(!reads.answer(first), "it came after a newer one");
        let running = reads.ask();
        reads.drop_running();
        assert!(!reads.answer(running), "a phone was signed out since");
        let next = reads.ask();
        assert!(reads.answer(next));
    }

    #[test]
    fn a_link_waits_until_a_list_from_after_its_end_has_no_new_phone() {
        let (start, before) = (Instant::now(), ["d_1".to_string()]);
        let until = start + LINK_FOR;
        let old = [pixel("d_1")];
        assert_eq!(news(&old, &before, start, until), LinkNews::Waits);
        assert_eq!(news(&old, &before, until, until), LinkNews::Expired);
        let both = [pixel("d_1"), pixel("d_2")];
        for asked in [start, until + LOOK_AGAIN] {
            assert_eq!(news(&both, &before, asked, until), LinkNews::Paired("Pixel".into()));
        }
    }

    #[test]
    fn a_row_says_what_the_host_knows_of_the_phone() {
        let mut phone = pixel("d_1");
        assert_eq!(facts(&phone), "android · paired 2026-12-10 · last used 2026-12-14");
        phone.platform.clear();
        phone.last_used_at = None;
        assert_eq!(facts(&phone), "paired 2026-12-10");
    }
}
