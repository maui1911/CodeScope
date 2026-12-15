//! The Bot hosts page of the Settings dialog: the hosts this CodeScope is paired with, how each
//! answered, and *+ Add host* (`docs/bots/README.md` §6).

use std::sync::Arc;

use codescope_core::Theme;
use codescope_core::bot_hosts::{BotHost, HostError};
use gpui::{
    AnyElement, Context, Hsla, InteractiveElement, IntoElement, MouseButton, ParentElement,
    SharedString, Styled, div, px,
};

use crate::app::AppShell;
use crate::bot_hosts::HostCheck;
use crate::theme;

/// What a row says of its host's last check, and in which colour.
fn check_line(check: Option<&HostCheck>, muted: Hsla) -> (SharedString, Hsla) {
    match check {
        None | Some(HostCheck::Checking(_)) => ("Checking…".into(), muted),
        Some(HostCheck::Answered(info)) => {
            (format!("Online · codescope-bots {}", info.version).into(), theme::signal_ok())
        }
        Some(HostCheck::Failed(HostError::SignedOut)) => {
            (HostError::SignedOut.to_string().into(), theme::danger())
        }
        Some(HostCheck::Failed(err)) => (err.to_string().into(), theme::signal_review()),
    }
}

/// Whether the host serves the phone page, so that there are phones to pair.
fn has_phone_page(check: Option<&HostCheck>) -> bool {
    let Some(HostCheck::Answered(info)) = check else { return false };
    info.features.iter().any(|feature| feature == "phones")
}

fn scopes(host: &BotHost) -> String {
    host.scopes.iter().map(|scope| scope.as_str()).collect::<Vec<_>>().join(" · ")
}

impl AppShell {
    pub(super) fn render_bot_hosts_page(
        &self,
        theme: &Arc<Theme>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let ink = theme::ink(theme);
        let muted = theme::ink_muted(theme);
        let ghost = theme::ink_ghost(theme);
        let divider = theme::divider(theme);
        let canvas = theme::canvas(theme);
        let frost = theme::frost_10(theme);

        let note = |text: SharedString| div().text_size(px(12.0)).text_color(ghost).child(text);
        let button = |id: (&'static str, usize), label: &'static str, color: Hsla| {
            div()
                .id(id)
                .flex_shrink_0()
                .px(px(10.0))
                .py(px(6.0))
                .border_1()
                .border_color(divider)
                .rounded(px(6.0))
                .text_size(px(12.0))
                .text_color(color)
                .cursor_pointer()
                .hover(move |s| s.bg(frost))
                .child(label)
        };

        let state = &self.bot_hosts;
        let rows: Vec<_> = state
            .hosts
            .hosts
            .iter()
            .enumerate()
            .map(|(i, host)| {
                let check = state.checks.get(&host.device_id);
                let signed_out = matches!(check, Some(HostCheck::Failed(HostError::SignedOut)));
                let (said, color) = check_line(check, muted);
                let paired_on = host.paired_at.get(..10).unwrap_or(&host.paired_at);
                let facts = format!("{} · {} · paired {paired_on}", scopes(host), host.device_id);
                let again = host.clone();
                let serves_phones = has_phone_page(check).then(|| host.clone());
                let forget_id = host.host_id.clone();
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_3()
                    .p_3()
                    .bg(canvas)
                    .border_1()
                    .border_color(divider)
                    .rounded(px(8.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .flex()
                            .flex_col()
                            .gap(px(3.0))
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .gap_2()
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .text_size(px(13.0))
                                            .font_weight(gpui::FontWeight::SEMIBOLD)
                                            .text_color(ink)
                                            .child(host.host_name.clone()),
                                    )
                                    .child(
                                        div()
                                            .min_w(px(0.0))
                                            .truncate()
                                            .text_size(px(13.0))
                                            .text_color(muted)
                                            .child(host.url.clone()),
                                    ),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .font(theme::font_mono())
                                    .text_size(px(11.0))
                                    .text_color(ghost)
                                    .child(facts),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(6.0))
                                    .text_size(px(12.0))
                                    .text_color(color)
                                    .child(
                                        div().flex_shrink_0().size(px(6.0)).rounded_full().bg(color),
                                    )
                                    .child(div().min_w(px(0.0)).truncate().child(said)),
                            ),
                    )
                    .children(signed_out.then(|| {
                        button(("settings-bot-host-again", i), "Pair again", ink).on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, window, cx| {
                                cx.stop_propagation();
                                this.open_add_bot_host_dialog(Some(&again), window, cx);
                            }),
                        )
                    }))
                    .children(serves_phones.map(|host| {
                        button(("settings-bot-host-phones", i), "Phones", ink).on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, window, cx| {
                                cx.stop_propagation();
                                this.open_phones_dialog(host.clone(), window, cx);
                            }),
                        )
                    }))
                    .child(
                        button(("settings-bot-host-forget", i), "Forget", theme::danger())
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, window, cx| {
                                    cx.stop_propagation();
                                    this.forget_bot_host(forget_id.clone(), window, cx);
                                }),
                            ),
                    )
            })
            .collect();

        let unreadable = state.error.as_ref().map(|err| {
            let color = theme::danger();
            div()
                .px_3()
                .py(px(10.0))
                .bg(Hsla { a: 0.08, ..color })
                .border_1()
                .border_color(Hsla { a: 0.35, ..color })
                .rounded(px(8.0))
                .text_size(px(12.0))
                .text_color(ink)
                .child(format!(
                    "CodeScope can't read its bot hosts and leaves the file as it is: {err}"
                ))
        });

        div()
            .flex()
            .flex_col()
            .gap(px(10.0))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .child(
                        div()
                            .flex_1()
                            .text_size(px(13.0))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(ink)
                            .child("Bot hosts"),
                    )
                    .child(button(("settings-bot-host-add", 0), "+ Add host", ink).on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, window, cx| {
                            cx.stop_propagation();
                            this.open_add_bot_host_dialog(None, window, cx);
                        }),
                    )),
            )
            .children(unreadable)
            .children(rows)
            .children((state.hosts.hosts.is_empty() && state.error.is_none()).then(|| {
                note(
                    "No bot hosts yet. Run codescope-bots ctl pair on a host, then add it here \
                     with the code it prints."
                        .into(),
                )
            }))
            .child(note(
                "Each host's device token stays in bot_hosts.json, for this machine and this \
                 build only. Forget deletes it here; the host keeps the device until you run \
                 codescope-bots ctl devices revoke on it."
                    .into(),
            ))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use codescope_bots_proto::api::HostInfo;

    fn info(api_version: u32) -> HostInfo {
        HostInfo {
            name: "ops".into(),
            version: "0.0.1".into(),
            api_version,
            features: vec![],
            backends: vec![],
        }
    }

    #[test]
    fn a_host_has_phones_once_it_serves_their_page() {
        let mut host = info(1);
        assert!(!has_phone_page(Some(&HostCheck::Answered(host.clone()))));
        host.features = vec!["connectors".into(), "phones".into()];
        assert!(has_phone_page(Some(&HostCheck::Answered(host))));
        assert!(!has_phone_page(None));
    }

    #[test]
    fn a_row_says_what_the_last_check_found() {
        let muted = gpui::black();
        let said = |check: Option<HostCheck>| check_line(check.as_ref(), muted).0.to_string();
        assert_eq!(said(None), "Checking…");
        assert_eq!(said(Some(HostCheck::Answered(info(1)))), "Online · codescope-bots 0.0.1");
        assert_eq!(said(Some(HostCheck::Checking(3))), "Checking…");
        assert_eq!(
            said(Some(HostCheck::Failed(HostError::NeedsNewerApp(2)))),
            "Speaks API v2, newer than this CodeScope reads. Update CodeScope."
        );
        assert_eq!(
            said(Some(HostCheck::Failed(HostError::SignedOut))),
            "Signed out by the host. Pair again."
        );
        assert_eq!(
            said(Some(HostCheck::Failed(HostError::Unreachable("refused".into())))),
            "No answer: refused"
        );
    }
}
