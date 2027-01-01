//! The Agents page of the Settings dialog: the agents in a list, and for the one picked there
//! whether it is the default, its extra arguments and, for Claude Code, its permission mode.

use std::sync::Arc;

use codescope_core::{AgentOverride, AgentRegistry, CLAUDE_PERMISSION_MODES, Settings, Theme};
use gpui::{
    AnyElement, Context, InteractiveElement, IntoElement, MouseButton, ParentElement,
    SharedString, Styled, div, px,
};

use super::{SettingsDialogState, SettingsField, id_hash};
use crate::app::AppShell;
use crate::theme;

/// The arguments of `change` as the text field shows them.
pub(super) fn args_text(change: Option<&AgentOverride>) -> String {
    change.map(|change| change.args.join(" ")).unwrap_or_default()
}

/// `change` with the arguments typed in `text`; unchanged text keeps the stored arguments.
pub(super) fn with_args(change: Option<&AgentOverride>, text: &str) -> AgentOverride {
    let mut next = change.cloned().unwrap_or_default();
    if text != args_text(change) {
        next.args = text.split_whitespace().map(str::to_string).collect();
    }
    next
}

/// `change` with Claude Code's permission mode set to `mode`.
pub(super) fn with_permission_mode(
    change: Option<&AgentOverride>,
    mode: Option<String>,
) -> AgentOverride {
    AgentOverride { permission_mode: mode, ..change.cloned().unwrap_or_default() }
}

/// `change` with reaching the agents of other projects turned on or off.
pub(super) fn with_reach(change: Option<&AgentOverride>, on: bool) -> AgentOverride {
    AgentOverride { reach_projects: on, ..change.cloned().unwrap_or_default() }
}

/// Make `id` the default agent, and flag only that profile in the user's own `agents` list.
pub(super) fn make_default(settings: &mut Settings, id: &str) {
    settings.default_agent = id.to_string();
    for agent in &mut settings.agents {
        agent.is_default = agent.id.eq_ignore_ascii_case(id);
    }
}

/// Copy the default agent, and the overrides the dialog changed since it opened, onto `latest`.
pub(super) fn take_agent_fields(draft: &Settings, opened: &Settings, latest: &mut Settings) {
    make_default(latest, &draft.default_agent);
    let ids = draft.agent_overrides.keys().chain(opened.agent_overrides.keys());
    for id in ids {
        let wanted = draft.agent_override(id);
        if wanted != opened.agent_override(id) {
            latest.set_agent_override(id, wanted.cloned().unwrap_or_default());
        }
    }
}

/// The permission-mode chips: *Not set*, the offered modes, and a stored mode Settings
/// doesn't offer.
fn permission_choices(current: Option<&str>) -> Vec<Option<String>> {
    let mut choices: Vec<Option<String>> = std::iter::once(None)
        .chain(CLAUDE_PERMISSION_MODES.iter().map(|mode| Some(mode.to_string())))
        .collect();
    if let Some(current) = current
        && !CLAUDE_PERMISSION_MODES.contains(&current)
    {
        choices.push(Some(current.to_string()));
    }
    choices
}

impl SettingsDialogState {
    /// Store the text of *Extra arguments* on the agent shown.
    pub(super) fn commit_agent_args(&mut self) {
        let next = with_args(self.draft.agent_override(&self.agent), self.agent_args_field.text());
        self.draft.set_agent_override(&self.agent, next);
    }

    /// Show agent `id` in the details pane, keeping what was typed for the previous one.
    pub(super) fn show_agent(&mut self, id: &str) {
        self.commit_agent_args();
        self.agent = id.to_string();
        self.agent_args_field.set_text(args_text(self.draft.agent_override(id)));
        self.focused_field = SettingsField::AgentArgs;
    }
}

impl AppShell {
    /// Show agent `id` in the Agents page's details pane.
    pub fn settings_show_agent(&mut self, id: String, cx: &mut Context<Self>) {
        if let Some(state) = self.settings_dialog.as_mut() {
            state.show_agent(&id);
            state.error = None;
            cx.notify();
        }
    }

    /// Make agent `id` the draft's default agent.
    pub fn settings_set_default_agent(&mut self, id: String, cx: &mut Context<Self>) {
        if let Some(state) = self.settings_dialog.as_mut() {
            make_default(&mut state.draft, &id);
            state.error = None;
            cx.notify();
        }
    }

    /// Set the permission mode of the agent shown; `None` leaves Claude Code's own.
    pub fn settings_set_permission_mode(&mut self, mode: Option<String>, cx: &mut Context<Self>) {
        if let Some(state) = self.settings_dialog.as_mut() {
            let next = with_permission_mode(state.draft.agent_override(&state.agent), mode);
            let id = state.agent.clone();
            state.draft.set_agent_override(&id, next);
            state.error = None;
            cx.notify();
        }
    }

    /// Turn reaching the agents of other projects on or off for the agent shown.
    pub fn settings_toggle_reach(&mut self, cx: &mut Context<Self>) {
        if let Some(state) = self.settings_dialog.as_mut() {
            let change = state.draft.agent_override(&state.agent);
            let next = with_reach(change, !change.is_some_and(|change| change.reach_projects));
            let id = state.agent.clone();
            state.draft.set_agent_override(&id, next);
            state.error = None;
            cx.notify();
        }
    }

    pub(super) fn render_agents_page(
        &self,
        state: &SettingsDialogState,
        args_input: impl IntoElement,
        theme: &Arc<Theme>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let ink = theme::ink(theme);
        let muted = theme::ink_muted(theme);
        let ghost = theme::ink_ghost(theme);
        let divider = theme::divider(theme);
        let canvas = theme::canvas(theme);
        let accent = theme::accent(theme);
        let frost = theme::frost_10(theme);

        let heading = |text: &'static str| {
            div()
                .text_size(px(13.0))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(ink)
                .child(text)
        };
        let note = |text: &'static str| div().text_size(px(12.0)).text_color(ghost).child(text);
        let tick = |on: bool| {
            div()
                .mt(px(2.0))
                .w(px(16.0))
                .h(px(16.0))
                .flex_shrink_0()
                .rounded(px(3.0))
                .border_1()
                .border_color(if on { accent } else { divider })
                .bg(if on { accent } else { canvas })
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(11.0))
                .text_color(if on { canvas } else { gpui::transparent_black() })
                .child("✓")
        };

        let registry = AgentRegistry::from_settings(&state.draft);
        let default_id = registry.get_default().map(|agent| agent.id.clone());
        let is_default = |id: &str| default_id.as_deref().is_some_and(|d| d.eq_ignore_ascii_case(id));
        let shown = registry.get_by_id(&state.agent).or_else(|| registry.get_default());

        let rows = registry.get_all().iter().map(|profile| {
            let selected = shown.is_some_and(|shown| shown.id == profile.id);
            let id = profile.id.clone();
            let name: SharedString = profile.display_name.clone().into();
            div()
                .id(("settings-agent-row", id_hash(&profile.id)))
                .flex()
                .flex_row()
                .items_center()
                .gap_2()
                .px_3()
                .py_2()
                .rounded(px(6.0))
                .bg(if selected { accent } else { canvas })
                .text_size(px(13.0))
                .text_color(if selected { canvas } else { ink })
                .cursor_pointer()
                .hover(move |s| if selected { s } else { s.bg(frost) })
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.settings_show_agent(id.clone(), cx);
                    }),
                )
                .child(div().flex_1().min_w(px(0.0)).truncate().child(name))
                .children(is_default(&profile.id).then(|| {
                    div()
                        .text_size(px(11.0))
                        .text_color(if selected { canvas } else { ghost })
                        .child("default")
                }))
        });
        let list = div()
            .w(px(220.0))
            .flex_shrink_0()
            .flex()
            .flex_col()
            .gap_2()
            .child(heading("Agents"))
            .child(div().flex().flex_col().gap_1().children(rows));

        let Some(profile) = shown else {
            return list.into_any_element();
        };
        let id = profile.id.clone();
        let default_on = is_default(&id);
        let default_row = div()
            .id("settings-agent-default")
            .flex()
            .flex_row()
            .items_start()
            .gap(px(10.0))
            .cursor_pointer()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.settings_set_default_agent(id.clone(), cx);
                }),
            )
            .child(tick(default_on))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(div().text_size(px(13.0)).text_color(ink).child("Default agent"))
                    .child(note("New sessions start it, and projects that don't pick an agent.")),
            );

        let args_section = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(heading("Extra arguments"))
            .child(args_input)
            .child(note(
                "Added to every new and resumed session of this agent, as typed into the shell.",
            ));

        let mode_section = profile.runs_claude_code().then(|| {
            let current = state.draft.agent_override(&profile.id);
            let current = current.and_then(|change| change.permission_mode.as_deref());
            let chips = permission_choices(current).into_iter().enumerate().map(|(i, mode)| {
                let chosen = mode.as_deref() == current;
                let label: SharedString = mode.clone().unwrap_or_else(|| "Not set".into()).into();
                div()
                    .id(("settings-permission-mode", i))
                    .px_2()
                    .py(px(3.0))
                    .text_size(px(12.0))
                    .rounded(px(5.0))
                    .border_1()
                    .border_color(if chosen { accent } else { divider })
                    .text_color(if chosen { ink } else { muted })
                    .bg(if chosen { frost } else { gpui::transparent_black() })
                    .cursor_pointer()
                    .hover(move |s| s.text_color(ink))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.settings_set_permission_mode(mode.clone(), cx);
                        }),
                    )
                    .child(label)
            });
            div()
                .flex()
                .flex_col()
                .gap_2()
                .child(heading("Permission mode"))
                .child(div().flex().flex_row().flex_wrap().gap_1().children(chips))
                .child(note("Not set leaves the mode to Claude Code's own settings."))
        });

        let reach_row = profile.runs_claude_code().then(|| {
            let current = state.draft.agent_override(&profile.id);
            div()
                .id("settings-agent-reach")
                .flex()
                .flex_row()
                .items_start()
                .gap(px(10.0))
                .cursor_pointer()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        cx.stop_propagation();
                        this.settings_toggle_reach(cx);
                    }),
                )
                .child(tick(current.is_some_and(|change| change.reach_projects)))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .child(
                            div()
                                .text_size(px(13.0))
                                .text_color(ink)
                                .child("Reach the agents of other projects"),
                        )
                        .child(note(
                            "It can ask CodeScope for a project's agent, and CodeScope starts one \
                             when none is open. You are asked the first time.",
                        )),
                )
        });

        let command: SharedString = profile.command.clone().into();
        let details = div()
            .flex_1()
            .min_w(px(0.0))
            .flex()
            .flex_col()
            .gap(px(20.0))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(
                        div()
                            .text_size(px(15.0))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(ink)
                            .child(SharedString::from(profile.display_name.clone())),
                    )
                    .child(div().text_size(px(12.0)).text_color(ghost).child(command)),
            )
            .child(default_row)
            .child(args_section)
            .children(mode_section)
            .children(reach_row)
            .child(note("Applies from the next start or resume; a running session keeps its own."));

        div()
            .flex()
            .flex_row()
            .gap_6()
            .child(list)
            .child(details)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn auto() -> AgentOverride {
        AgentOverride { permission_mode: Some("auto".into()), ..Default::default() }
    }

    #[test]
    fn reaching_other_projects_keeps_the_rest_and_leaves_nothing_when_off() {
        let on = with_reach(Some(&auto()), true);
        assert!(on.reach_projects);
        assert_eq!(with_reach(Some(&on), false), auto());
        assert!(with_reach(None, false).is_empty());
    }

    #[test]
    fn typed_arguments_split_on_whitespace_and_keep_the_permission_mode() {
        let next = with_args(Some(&auto()), "  --model   opus ");
        assert_eq!(next.args, ["--model", "opus"]);
        assert_eq!(next.permission_mode.as_deref(), Some("auto"));
    }

    #[test]
    fn unchanged_text_keeps_the_stored_arguments() {
        let stored = AgentOverride {
            args: vec!["--append-system-prompt".into(), "be brief".into()],
            ..Default::default()
        };
        let text = args_text(Some(&stored));
        assert_eq!(text, "--append-system-prompt be brief");
        assert_eq!(with_args(Some(&stored), &text), stored);
    }

    #[test]
    fn clearing_the_arguments_and_the_mode_leaves_nothing_to_store() {
        let cleared = with_args(Some(&auto()), "");
        let cleared = with_permission_mode(Some(&cleared), None);
        assert!(cleared.is_empty());
        assert!(with_args(None, "").is_empty());
    }

    #[test]
    fn a_permission_mode_keeps_the_arguments() {
        let stored = AgentOverride { args: vec!["--verbose".into()], ..Default::default() };
        let next = with_permission_mode(Some(&stored), Some("plan".into()));
        assert_eq!(next.args, ["--verbose"]);
        assert_eq!(next.permission_mode.as_deref(), Some("plan"));
    }

    #[test]
    fn the_choices_start_with_not_set_and_keep_a_mode_settings_does_not_offer() {
        let offered = permission_choices(Some("auto"));
        assert_eq!(offered.first(), Some(&None));
        assert_eq!(offered.len(), 1 + CLAUDE_PERMISSION_MODES.len());
        let kept = permission_choices(Some("dontAsk"));
        assert_eq!(kept.last(), Some(&Some("dontAsk".to_string())));
    }
}
