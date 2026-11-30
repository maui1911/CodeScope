//! Project settings dialog: what a project sets for the board dispatches on it (ADR-0027), kept
//! on the project in `projects.json`. Every field left empty keeps the default.

use std::sync::Arc;

use codescope_core::board::dispatch::Round;
use codescope_core::board::dispatch_settings::{
    DispatchSettings, PhaseAgents, REPAIR_SKILL, SkillNames, WorktreePool, is_reviewer,
    is_skill_name, reviewers_in,
};
use codescope_core::board::setup::{SETUP_SCRIPT, TEARDOWN_SCRIPT};
use codescope_core::{ProjectsConfig, Theme};
use gpui::prelude::FluentBuilder as _;
use gpui::{
    Context, FocusHandle, InteractiveElement, IntoElement, KeyDownEvent, MouseButton,
    MouseDownEvent, ParentElement, ScrollHandle, SharedString, StatefulInteractiveElement, Styled,
    Window, anchored, deferred, div, point, px,
};

use crate::app::{AppShell, ToastKind};
use crate::text_field::{TextField, focused_caret_style, render_input_content};
use crate::theme;

const BESIDE_THE_BODY: f32 = 250.0;
const BODY_AT_LEAST: f32 = 160.0;

const MOST_POOL_WORKTREES: u32 = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Input {
    SetupCommand,
    TeardownCommand,
    PoolSize,
    SetupInputs,
    Research,
    Implement,
    AddressReview,
    Repair,
    Reviewers,
}

const INPUTS: [Input; 9] = [
    Input::SetupCommand,
    Input::TeardownCommand,
    Input::PoolSize,
    Input::SetupInputs,
    Input::Research,
    Input::Implement,
    Input::AddressReview,
    Input::Repair,
    Input::Reviewers,
];

const SETTING_INPUTS: [Input; 6] = [
    Input::SetupCommand,
    Input::Research,
    Input::Implement,
    Input::AddressReview,
    Input::Repair,
    Input::Reviewers,
];

impl Input {
    fn index(self) -> usize {
        INPUTS.iter().position(|input| *input == self).unwrap_or_default()
    }

    fn after(self, step: isize) -> Input {
        let count = INPUTS.len() as isize;
        INPUTS[(self.index() as isize + step).rem_euclid(count) as usize]
    }

    fn label(self) -> &'static str {
        match self {
            Input::SetupCommand => "Setup command",
            Input::TeardownCommand => "Teardown command",
            Input::PoolSize => "Pool size",
            Input::SetupInputs => "Set up again when these change",
            Input::Research => "Research",
            Input::Implement => "Implementation",
            Input::AddressReview => "Review",
            Input::Repair => "Repair",
            Input::Reviewers => "Reviewers",
        }
    }

    fn default_skill(self) -> &'static str {
        match self {
            Input::SetupCommand
            | Input::TeardownCommand
            | Input::PoolSize
            | Input::SetupInputs
            | Input::Reviewers => "",
            Input::Research => Round::Research.skill(),
            Input::Implement => Round::Implementation.skill(),
            Input::AddressReview => Round::Review.skill(),
            Input::Repair => REPAIR_SKILL,
        }
    }

    fn section(self) -> usize {
        match self {
            Input::SetupCommand | Input::TeardownCommand => 0,
            Input::PoolSize | Input::SetupInputs => 1,
            Input::Research | Input::Implement | Input::AddressReview | Input::Repair => 3,
            Input::Reviewers => 4,
        }
    }

    fn id(self) -> &'static str {
        match self {
            Input::SetupCommand => "project-settings-setup",
            Input::TeardownCommand => "project-settings-teardown",
            Input::PoolSize => "project-settings-pool-size",
            Input::SetupInputs => "project-settings-setup-inputs",
            Input::Research => "project-settings-research",
            Input::Implement => "project-settings-implement",
            Input::AddressReview => "project-settings-review",
            Input::Repair => "project-settings-repair",
            Input::Reviewers => "project-settings-reviewers",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Research,
    Implementation,
}

impl Phase {
    fn label(self) -> &'static str {
        match self {
            Phase::Research => "Research",
            Phase::Implementation => "Implementation",
        }
    }

    fn chip_id(self) -> &'static str {
        match self {
            Phase::Research => "project-settings-research-agent",
            Phase::Implementation => "project-settings-implementation-agent",
        }
    }

    fn agent(self, agents: &PhaseAgents) -> Option<&str> {
        match self {
            Phase::Research => agents.research.as_deref(),
            Phase::Implementation => agents.implementation.as_deref(),
        }
    }

    fn set_agent(self, agents: &mut PhaseAgents, id: Option<String>) {
        match self {
            Phase::Research => agents.research = id,
            Phase::Implementation => agents.implementation = id,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct AgentChip {
    id: Option<String>,
    label: String,
    chosen: bool,
}

fn agent_chips(
    set: Option<&str>,
    choices: &[(String, String)],
    own: Option<&str>,
) -> Vec<AgentChip> {
    let set = set.filter(|id| !id.is_empty());
    let own = own.map_or("Project's agent".to_string(), |name| format!("Project's agent ({name})"));
    let mut chips = vec![AgentChip {
        id: None,
        label: own,
        chosen: set.is_none(),
    }];
    chips.extend(choices.iter().map(|(id, name)| AgentChip {
        id: Some(id.clone()),
        label: name.clone(),
        chosen: set == Some(id.as_str()),
    }));
    if let Some(set) = set.filter(|set| choices.iter().all(|(id, _)| id != set)) {
        chips.push(AgentChip {
            id: Some(set.to_string()),
            label: format!("{set} (unavailable)"),
            chosen: true,
        });
    }
    chips
}

pub(crate) struct ProjectSettingsDialogState {
    focus_handle: FocusHandle,
    project_id: String,
    project_name: String,
    focused: Input,
    fields: [TextField; 9],
    scroll: ScrollHandle,
    stored_command: Option<String>,
    stored_teardown: Option<String>,
    pooled: bool,
    agents: PhaseAgents,
    agent_choices: Vec<(String, String)>,
    own_agent: Option<String>,
    error: Option<String>,
}

impl ProjectSettingsDialogState {
    fn field(&self, input: Input) -> &TextField {
        &self.fields[input.index()]
    }

    fn field_mut(&mut self, input: Input) -> &mut TextField {
        &mut self.fields[input.index()]
    }
}

fn one_line(text: &str) -> String {
    let lines: Vec<&str> = text.lines().map(str::trim).filter(|line| !line.is_empty()).collect();
    lines.join("; ")
}

fn pasted_line(input: Input, text: &str) -> Result<String, String> {
    let mut lines = text.lines().map(str::trim).filter(|line| !line.is_empty());
    if matches!(input, Input::Reviewers | Input::SetupInputs) {
        return Ok(lines.collect::<Vec<_>>().join(", "));
    }
    let first = lines.next().unwrap_or_default().to_string();
    if lines.next().is_none() {
        return Ok(first);
    }
    Err(match input {
        Input::SetupCommand => format!(
            "The setup command is one line: separate commands with ; or put them in \
             {SETUP_SCRIPT}."
        ),
        Input::TeardownCommand => format!(
            "The teardown command is one line: separate commands with ; or put them in \
             {TEARDOWN_SCRIPT}."
        ),
        _ => "A skill's name is one line.".to_string(),
    })
}

fn fields_of(settings: &DispatchSettings, default_size: usize) -> [TextField; 9] {
    let text = |value: &Option<String>| {
        TextField::with_text(value.as_deref().map(one_line).unwrap_or_default())
    };
    let skills = &settings.skills;
    let pool = settings.pool.as_ref();
    let size = pool.map_or(default_size.max(1), |pool| pool.size() as usize);
    let inputs = pool.map(|pool| pool.setup_inputs.join(", ")).unwrap_or_default();
    [
        text(&settings.setup_command),
        text(&settings.teardown_command),
        TextField::with_text(size.to_string()),
        TextField::with_text(inputs),
        text(&skills.research),
        text(&skills.implement),
        text(&skills.address_review),
        text(&skills.repair),
        TextField::with_text(reviewers_of(settings)),
    ]
}

fn reviewers_of(settings: &DispatchSettings) -> String {
    let valid: Vec<&str> = settings
        .reviewers
        .iter()
        .map(String::as_str)
        .filter(|name| is_reviewer(name))
        .collect();
    valid.join(", ")
}

fn skill_name(input: Input, text: &str) -> Result<Option<String>, String> {
    let name = text.trim();
    if name.is_empty() || name == input.default_skill() {
        return Ok(None);
    }
    if !is_skill_name(name) {
        let label = input.label();
        return Err(format!(
            "\u{201c}{name}\u{201d} can't be the {label} skill: a skill's name has lowercase \
             letters, digits and single hyphens, like fix-ci."
        ));
    }
    Ok(Some(name.to_string()))
}

fn read_settings(
    texts: [&str; 6],
    stored_command: Option<&str>,
) -> Result<DispatchSettings, String> {
    let [command, research, implement, address_review, repair, reviewers] = texts;
    Ok(DispatchSettings {
        skills: SkillNames {
            research: skill_name(Input::Research, research)?,
            implement: skill_name(Input::Implement, implement)?,
            address_review: skill_name(Input::AddressReview, address_review)?,
            repair: skill_name(Input::Repair, repair)?,
        },
        setup_command: command_in(command, stored_command),
        reviewers: reviewers_in(reviewers).map_err(|name| {
            format!(
                "\u{201c}{name}\u{201d} can't be a reviewer: a reviewer is a GitHub login, or \
                 a team as org/team."
            )
        })?,
        ..DispatchSettings::default()
    })
}

/// The command a field holds: the `stored` one while the field still shows it on one line, so
/// a command of several lines stays as it was.
fn command_in(text: &str, stored: Option<&str>) -> Option<String> {
    let command = match stored {
        Some(stored) if text == one_line(stored) => stored.trim(),
        _ => text.trim(),
    };
    (!command.is_empty()).then(|| command.to_string())
}

/// The pool `size` and `inputs` say, when `pooled`: a whole number of worktrees, and files and
/// folders separated by commas; else why they can't.
fn read_pool(pooled: bool, size: &str, inputs: &str) -> Result<Option<WorktreePool>, String> {
    if !pooled {
        return Ok(None);
    }
    let size = size.trim();
    let most = MOST_POOL_WORKTREES;
    let Some(size) = size.parse::<u32>().ok().filter(|size| (1..=most).contains(size)) else {
        return Err(format!(
            "\u{201c}{size}\u{201d} can't be the pool's size: enter a number from 1 to {most}."
        ));
    };
    let setup_inputs = inputs
        .split(',')
        .map(|input| input.trim().replace('\\', "/"))
        .filter(|input| !input.is_empty())
        .collect();
    Ok(Some(WorktreePool { size, setup_inputs }))
}

impl AppShell {
    pub(crate) fn open_project_settings_dialog(
        &mut self,
        project_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.project_settings_dialog.is_some() {
            return;
        }
        match ProjectsConfig::load(self.paths_ref()) {
            Ok(projects) => self.projects = projects,
            Err(err) => {
                let detail = format!("Couldn't read projects.json: {err:#}");
                self.push_toast(
                    ToastKind::Err,
                    "Can't open project settings",
                    Some(detail.into()),
                    cx,
                );
                return;
            }
        }
        let Some(project) = self.projects.project(project_id).cloned() else {
            return;
        };
        let (agent_choices, own_agent) = self.round_agents(&project);
        let focus_handle = cx.focus_handle();
        focus_handle.focus(window);
        self.project_settings_dialog = Some(ProjectSettingsDialogState {
            focus_handle,
            project_id: project.id.clone(),
            project_name: project.name.clone(),
            focused: Input::SetupCommand,
            fields: fields_of(&project.dispatch, self.settings.dispatch_limit),
            scroll: ScrollHandle::new(),
            stored_command: project.dispatch.setup_command.clone(),
            stored_teardown: project.dispatch.teardown_command.clone(),
            pooled: project.dispatch.pool.is_some(),
            agents: project.dispatch.agents.clone(),
            agent_choices,
            own_agent,
            error: None,
        });
        cx.notify();
    }

    fn cancel_project_settings_dialog(&mut self, cx: &mut Context<Self>) {
        if self.project_settings_dialog.take().is_some() {
            cx.notify();
        }
    }

    fn submit_project_settings_dialog(&mut self, cx: &mut Context<Self>) {
        let Some(state) = self.project_settings_dialog.as_mut() else {
            return;
        };
        let texts = SETTING_INPUTS.map(|input| state.field(input).text());
        let (size, inputs) = (state.field(Input::PoolSize), state.field(Input::SetupInputs));
        let pool = read_pool(state.pooled, size.text(), inputs.text());
        let read = read_settings(texts, state.stored_command.as_deref());
        let teardown = state.field(Input::TeardownCommand).text();
        let settings = match read.and_then(|settings| Ok((settings, pool?))) {
            Ok((settings, pool)) => DispatchSettings {
                teardown_command: command_in(teardown, state.stored_teardown.as_deref()),
                agents: state.agents.clone(),
                pool,
                ..settings
            },
            Err(err) => {
                state.error = Some(err);
                cx.notify();
                return;
            }
        };
        let project_id = state.project_id.clone();
        let saved = ProjectsConfig::reload_and_edit(self.paths_ref().as_ref(), |config| {
            let Some(project) = config.projects.iter_mut().find(|p| p.id == project_id) else {
                return Ok(false);
            };
            let changed = project.dispatch != settings;
            project.dispatch = settings;
            Ok(changed)
        });
        match saved {
            Ok((next, _)) => {
                self.project_settings_dialog = None;
                self.projects = next;
                self.mirror_projects_to_sidebar(cx);
            }
            Err(err) => {
                if let Some(state) = self.project_settings_dialog.as_mut() {
                    state.error = Some(format!("Couldn't save projects.json: {err:#}"));
                }
            }
        }
        cx.notify();
    }

    fn choose_pool(&mut self, pooled: bool, cx: &mut Context<Self>) {
        if let Some(state) = self.project_settings_dialog.as_mut() {
            state.pooled = pooled;
            state.error = None;
            cx.notify();
        }
    }

    fn choose_round_agent(&mut self, phase: Phase, id: Option<String>, cx: &mut Context<Self>) {
        if let Some(state) = self.project_settings_dialog.as_mut() {
            phase.set_agent(&mut state.agents, id);
            state.error = None;
            cx.notify();
        }
    }

    fn focus_project_settings_input(&mut self, input: Input, cx: &mut Context<Self>) {
        if let Some(state) = self.project_settings_dialog.as_mut() {
            state.focused = input;
            state.scroll.scroll_to_item(input.section());
            self.wake_text_blink(cx);
            cx.notify();
        }
    }

    fn edit_project_settings_input(
        &mut self,
        cx: &mut Context<Self>,
        edit: impl FnOnce(&mut TextField) -> bool,
    ) {
        let Some(state) = self.project_settings_dialog.as_mut() else {
            return;
        };
        let focused = state.focused;
        if !edit(state.field_mut(focused)) {
            return;
        }
        state.error = None;
        self.wake_text_blink(cx);
        cx.notify();
    }

    pub(crate) fn render_project_settings_dialog(
        &self,
        window: &mut Window,
        theme: &Arc<Theme>,
        cx: &mut Context<Self>,
    ) -> Option<gpui::AnyElement> {
        let state = self.project_settings_dialog.as_ref()?;
        let viewport = window.viewport_size();

        let divider = theme::divider(theme);
        let ink = theme::ink(theme);
        let ink_dim = theme::ink_dim(theme);
        let ink_muted = theme::ink_muted(theme);
        let ink_ghost = theme::ink_ghost(theme);
        let frost = theme::frost_10(theme);
        let accent = theme::accent(theme);
        let canvas = theme::canvas(theme);
        let blink_phase = self.text_blink_phase;

        let input_box = |input: Input| {
            let focused = state.focused == input;
            let mut style = focused_caret_style(theme, blink_phase);
            style.show_caret = focused && blink_phase;
            if focused {
                style = style.typing(&state.focus_handle);
            }
            let placeholder = match input {
                Input::SetupCommand | Input::TeardownCommand => "Nothing runs",
                Input::PoolSize => "1",
                Input::SetupInputs => "Cargo.lock, package-lock.json",
                Input::Reviewers => "Nobody is asked",
                _ => input.default_skill(),
            };
            div()
                .id(input.id())
                .flex_1()
                .px_3()
                .h(px(32.0))
                .bg(canvas)
                .border_1()
                .border_color(if focused { accent } else { divider })
                .rounded(px(6.0))
                .text_size(px(13.0))
                .font(theme::font_mono())
                .flex()
                .items_center()
                .cursor_text()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                        cx.stop_propagation();
                        window.prevent_default();
                        if let Some(state) = this.project_settings_dialog.as_mut() {
                            let field = state.field_mut(input);
                            if let Some(index) = field.index_for_window_point(event.position) {
                                field.set_caret(index);
                            }
                        }
                        this.focus_project_settings_input(input, cx);
                    }),
                )
                .child(render_input_content(
                    state.field(input),
                    SharedString::from(placeholder),
                    style,
                ))
        };

        let hint = |text: String| div().text_size(px(11.0)).text_color(ink_ghost).child(text);
        let heading = |text: &'static str| {
            div()
                .pt_2()
                .text_size(px(11.0))
                .text_color(accent)
                .child(text)
        };

        let header = div()
            .flex()
            .flex_col()
            .gap_1()
            .px_5()
            .pt_5()
            .child(div().text_size(px(11.0)).text_color(accent).child("PROJECT"))
            .child(div().text_size(px(20.0)).text_color(ink).child("Project settings"))
            .child(div().text_size(px(12.0)).text_color(ink_muted).child(format!(
                "How dispatches from a board run in {}. A field left empty keeps the default.",
                state.project_name
            )));

        let shell = if cfg!(windows) { "PowerShell" } else { "sh -e" };
        let setup = div()
            .flex()
            .flex_col()
            .gap_1()
            .child(heading("SETUP"))
            .child(input_box(Input::SetupCommand))
            .child(hint(format!(
                "Runs with {shell} in each new worktree whose default branch has no \
                 {SETUP_SCRIPT}, before the agent starts."
            )))
            .child(
                div()
                    .pt_2()
                    .text_size(px(12.0))
                    .text_color(ink_dim)
                    .child(Input::TeardownCommand.label()),
            )
            .child(input_box(Input::TeardownCommand))
            .child(hint(format!(
                "Runs the same way, with no {TEARDOWN_SCRIPT} there, right before a worktree \
                 where a setup ran is removed: to stop what the setup started."
            )));

        let mode_chip = |id: &'static str, label: &'static str, pooled: bool| {
            let chosen = state.pooled == pooled;
            div()
                .id(id)
                .px_2()
                .py(px(3.0))
                .text_size(px(12.0))
                .rounded(px(5.0))
                .border_1()
                .border_color(if chosen { accent } else { divider })
                .text_color(if chosen { ink } else { ink_dim })
                .when(chosen, |chip| chip.bg(frost))
                .cursor_pointer()
                .hover(move |style| style.text_color(ink))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.choose_pool(pooled, cx);
                    }),
                )
                .child(label)
        };
        let worktrees = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(heading("WORKTREES"))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .child(mode_chip("project-settings-fresh", "A new worktree per item", false))
                    .child(mode_chip("project-settings-pool", "A pool of", true))
                    .child(div().w(px(64.0)).flex().child(input_box(Input::PoolSize))),
            )
            .child(
                div()
                    .text_size(px(12.0))
                    .text_color(ink_dim)
                    .child(Input::SetupInputs.label()),
            )
            .child(input_box(Input::SetupInputs))
            .child(hint(
                "A pool's worktrees keep their build between items: a round takes a free one, \
                 or waits for one. The setup runs again there only when it changed, or one of \
                 these files or folders did. Worktrees you made yourself stay out."
                    .to_string(),
            ));

        let agent_row = |phase: Phase| {
            let chips = agent_chips(
                phase.agent(&state.agents),
                &state.agent_choices,
                state.own_agent.as_deref(),
            );
            let chips = chips.into_iter().enumerate().map(|(index, chip)| {
                let AgentChip { id, label, chosen } = chip;
                div()
                    .id((phase.chip_id(), index))
                    .px_2()
                    .py(px(3.0))
                    .text_size(px(12.0))
                    .rounded(px(5.0))
                    .border_1()
                    .border_color(if chosen { accent } else { divider })
                    .text_color(if chosen { ink } else { ink_dim })
                    .when(chosen, |chip| chip.bg(frost))
                    .cursor_pointer()
                    .hover(move |style| style.text_color(ink))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.choose_round_agent(phase, id.clone(), cx);
                        }),
                    )
                    .child(label)
            });
            div()
                .flex()
                .flex_row()
                .items_start()
                .gap_3()
                .child(
                    div()
                        .w(px(110.0))
                        .pt(px(3.0))
                        .text_size(px(12.0))
                        .text_color(ink_dim)
                        .child(phase.label()),
                )
                .child(div().flex_1().flex().flex_row().flex_wrap().gap_1().children(chips))
        };
        let agents = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(heading("AGENTS"))
            .child(agent_row(Phase::Research))
            .child(agent_row(Phase::Implementation))
            .child(hint(
                "Implementation also runs the review rounds and the repairs. An agent other \
                 than research's starts a new session in the same worktree, from the findings."
                    .to_string(),
            ));

        let skill_row = |input: Input| {
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap_3()
                .child(
                    div()
                        .w(px(110.0))
                        .text_size(px(12.0))
                        .text_color(ink_dim)
                        .child(input.label()),
                )
                .child(input_box(input))
        };
        let skills = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(heading("SKILLS"))
            .child(skill_row(Input::Research))
            .child(skill_row(Input::Implement))
            .child(skill_row(Input::AddressReview))
            .child(skill_row(Input::Repair))
            .child(hint(
                "The skill each round tells the agent to use. It finds it in the repository's \
                 skills or in your own; without one, CodeScope's own prompt runs."
                    .to_string(),
            ));

        let reviewers = div()
            .flex()
            .flex_col()
            .gap_1()
            .child(heading("REVIEWERS"))
            .child(input_box(Input::Reviewers))
            .child(hint(
                "GitHub logins, or the repository's teams as org/team. When CodeScope moves an \
                 item on to In review, they are asked to review the pull request its dispatch \
                 opened."
                    .to_string(),
            ));

        let fits = f32::from(viewport.height) - BESIDE_THE_BODY;
        let body = div()
            .id("project-settings-body")
            .max_h(px(fits.max(BODY_AT_LEAST)))
            .overflow_y_scroll()
            .track_scroll(&state.scroll)
            .px_5()
            .flex()
            .flex_col()
            .gap_3()
            .child(setup)
            .child(worktrees)
            .child(agents)
            .child(skills)
            .child(reviewers);

        let cancel_btn = div()
            .id("project-settings-cancel")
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
                    this.cancel_project_settings_dialog(cx);
                }),
            )
            .child("Cancel");

        let save_btn = div()
            .id("project-settings-save")
            .px_4()
            .py_2()
            .text_size(px(13.0))
            .text_color(canvas)
            .bg(accent)
            .rounded(px(6.0))
            .cursor_pointer()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    cx.stop_propagation();
                    this.submit_project_settings_dialog(cx);
                }),
            )
            .child("Save");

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
            .key_context("ProjectSettingsDialog")
            .on_key_down(cx.listener(handle_key_down))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|_, _, _, cx| cx.stop_propagation()),
            )
            .child(header)
            .child(body)
            .children(state.error.clone().map(|err| {
                div()
                    .px_5()
                    .text_size(px(12.0))
                    .text_color(theme::danger())
                    .child(err)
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
                    .child(save_btn),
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
                cx.listener(|this, _, _, cx| this.cancel_project_settings_dialog(cx)),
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
        let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) else {
            return;
        };
        let Some(state) = shell.project_settings_dialog.as_mut() else {
            return;
        };
        match pasted_line(state.focused, &text) {
            Ok(line) => shell.edit_project_settings_input(cx, |field| field.insert_str(&line)),
            Err(err) => {
                state.error = Some(err);
                cx.notify();
            }
        }
        return;
    }
    match keystroke.key.as_str() {
        "escape" => shell.cancel_project_settings_dialog(cx),
        "enter" => shell.submit_project_settings_dialog(cx),
        "tab" => {
            let step = if keystroke.modifiers.shift { -1 } else { 1 };
            if let Some(focused) = shell.project_settings_dialog.as_ref().map(|s| s.focused) {
                shell.focus_project_settings_input(focused.after(step), cx);
            }
        }
        "backspace" => shell.edit_project_settings_input(cx, TextField::backspace),
        "delete" => shell.edit_project_settings_input(cx, TextField::delete_forward),
        "left" => shell.edit_project_settings_input(cx, TextField::move_left),
        "right" => shell.edit_project_settings_input(cx, TextField::move_right),
        "home" => shell.edit_project_settings_input(cx, TextField::move_home),
        "end" => shell.edit_project_settings_input(cx, TextField::move_end),
        _ => {
            let typed: String = keystroke
                .key_char
                .as_deref()
                .unwrap_or_default()
                .chars()
                .filter(|c| !c.is_control())
                .collect();
            if !typed.is_empty() {
                shell.edit_project_settings_input(cx, |field| field.insert_str(&typed));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_form_sets_nothing() {
        let settings = read_settings(["", " ", "", "", "", " "], None).unwrap();
        assert!(settings.is_empty());
    }

    #[test]
    fn a_command_and_names_are_kept_without_the_spaces_around_them() {
        let texts = [" npm ci ", "dig", "", " answer-review", "fix-ci ", ""];
        let settings = read_settings(texts, None).unwrap();
        assert_eq!(settings.setup_command.as_deref(), Some("npm ci"));
        assert_eq!(settings.skills.research.as_deref(), Some("dig"));
        assert_eq!(settings.skills.implement, None);
        assert_eq!(settings.skills.address_review.as_deref(), Some("answer-review"));
        assert_eq!(settings.skills.repair.as_deref(), Some("fix-ci"));
    }

    #[test]
    fn a_default_name_typed_out_sets_nothing() {
        let texts = ["", "research", "implement", "address-review", "repair", ""];
        assert!(read_settings(texts, None).unwrap().is_empty());
    }

    #[test]
    fn a_pool_is_read_only_when_chosen_and_its_size_is_a_number_from_1() {
        assert_eq!(read_pool(false, "3", "Cargo.lock"), Ok(None));
        let pool = read_pool(true, " 2 ", " Cargo.lock, ,schema\\sql ,").unwrap().unwrap();
        assert_eq!(pool.size, 2);
        assert_eq!(pool.setup_inputs, ["Cargo.lock", "schema/sql"]);
        assert_eq!(read_pool(true, "1", "").unwrap().unwrap().setup_inputs, Vec::<String>::new());
        for bad in ["0", "", "two", "-1", "33"] {
            let err = read_pool(true, bad, "").unwrap_err();
            assert!(err.contains("can't be the pool's size"), "{bad}: {err}");
        }
    }

    #[test]
    fn the_pool_opens_as_it_was_saved_or_at_the_dispatch_limit() {
        let fresh = fields_of(&DispatchSettings::default(), 3);
        assert_eq!(fresh[Input::PoolSize.index()].text(), "3");
        assert_eq!(fresh[Input::SetupInputs.index()].text(), "");
        let pooled = DispatchSettings {
            pool: Some(WorktreePool {
                size: 2,
                setup_inputs: vec!["Cargo.lock".into(), "schema".into()],
            }),
            ..DispatchSettings::default()
        };
        let fields = fields_of(&pooled, 3);
        assert_eq!(fields[Input::PoolSize.index()].text(), "2");
        assert_eq!(fields[Input::SetupInputs.index()].text(), "Cargo.lock, schema");
        let pasted = pasted_line(Input::SetupInputs, "Cargo.lock\npackage-lock.json\n").unwrap();
        assert_eq!(pasted, "Cargo.lock, package-lock.json");
    }

    #[test]
    fn a_name_that_can_t_name_a_skill_says_which_and_why() {
        let err = read_settings(["", "", "", "", "Fix CI", ""], None).unwrap_err();
        assert_eq!(
            err,
            "\u{201c}Fix CI\u{201d} can't be the Repair skill: a skill's name has lowercase \
             letters, digits and single hyphens, like fix-ci."
        );
    }

    #[test]
    fn the_settings_open_as_they_were_saved() {
        let settings = DispatchSettings {
            skills: SkillNames {
                implement: Some("build-it".into()),
                ..SkillNames::default()
            },
            setup_command: Some("npm ci".into()),
            reviewers: vec!["ana".into(), "acme/web".into()],
            ..DispatchSettings::default()
        };
        let fields = fields_of(&settings, 3);
        let texts = SETTING_INPUTS.map(|input| fields[input.index()].text());
        assert_eq!(texts, ["npm ci", "", "build-it", "", "", "ana, acme/web"]);
        assert_eq!(read_settings(texts, None).unwrap(), settings);
    }

    #[test]
    fn a_stored_reviewer_that_isn_t_one_stays_out_of_the_field_and_isn_t_split() {
        let settings = DispatchSettings {
            reviewers: vec!["ana".into(), "ana k".into(), "acme/web".into()],
            ..DispatchSettings::default()
        };
        let fields = fields_of(&settings, 3);
        assert_eq!(fields[Input::Reviewers.index()].text(), "ana, acme/web");
    }

    #[test]
    fn a_command_of_several_lines_shows_on_one_line_and_stays_as_it_was() {
        let stored = "npm ci\r\n\n  npm run build\n";
        let settings = DispatchSettings {
            setup_command: Some(stored.into()),
            ..DispatchSettings::default()
        };
        let fields = fields_of(&settings, 3);
        let shown = fields[Input::SetupCommand.index()].text();
        assert_eq!(shown, "npm ci; npm run build");
        let kept = read_settings([shown, "", "", "", "", ""], Some(stored)).unwrap();
        assert_eq!(kept.setup_command.as_deref(), Some(stored.trim()));
        let changed = read_settings(["npm ci", "", "", "", "", ""], Some(stored)).unwrap();
        assert_eq!(changed.setup_command.as_deref(), Some("npm ci"));
        let cleared = read_settings(["", "", "", "", "", ""], Some(stored)).unwrap();
        assert_eq!(cleared.setup_command, None);
    }

    #[test]
    fn the_teardown_command_shows_in_its_own_field_and_reads_back() {
        let stored = "docker compose down\n  docker volume prune -f\n";
        let settings = DispatchSettings {
            teardown_command: Some(stored.into()),
            ..DispatchSettings::default()
        };
        let fields = fields_of(&settings, 3);
        let shown = fields[Input::TeardownCommand.index()].text();
        assert_eq!(shown, "docker compose down; docker volume prune -f");
        assert_eq!(fields[Input::SetupCommand.index()].text(), "");
        assert_eq!(command_in(shown, Some(stored)).as_deref(), Some(stored.trim()));
        assert_eq!(command_in(" ", Some(stored)), None);
        let pasted = pasted_line(Input::TeardownCommand, "a\nb").unwrap_err();
        assert!(pasted.starts_with("The teardown command is one line"), "{pasted}");
    }

    #[test]
    fn a_paste_takes_one_line() {
        assert_eq!(pasted_line(Input::Research, "dig\r\n"), Ok("dig".to_string()));
        assert_eq!(pasted_line(Input::SetupCommand, "\n npm ci \n"), Ok("npm ci".to_string()));
        let err = pasted_line(Input::SetupCommand, "npm ci\nnpm run build").unwrap_err();
        assert!(err.starts_with("The setup command is one line"), "{err}");
        assert!(pasted_line(Input::Repair, "fix\nci").is_err());
        let list = pasted_line(Input::Reviewers, "ana\r\n\n@bob\n");
        assert_eq!(list, Ok("ana, @bob".to_string()));
    }

    #[test]
    fn reviewers_are_kept_without_an_at_and_one_that_isn_t_a_login_says_which() {
        let texts = ["", "", "", "", "", " @ana acme/web, "];
        let settings = read_settings(texts, None).unwrap();
        assert_eq!(settings.reviewers, ["ana", "acme/web"]);
        let err = read_settings(["", "", "", "", "", "ana, b@b"], None).unwrap_err();
        assert_eq!(
            err,
            "\u{201c}b@b\u{201d} can't be a reviewer: a reviewer is a GitHub login, or a team \
             as org/team."
        );
    }

    #[test]
    fn the_project_s_agent_is_chosen_until_a_phase_names_another() {
        let choices = [
            ("claude-code".to_string(), "Claude Code".to_string()),
            ("codex".to_string(), "Codex".to_string()),
        ];
        let chosen = |chips: Vec<AgentChip>| {
            let labels = chips.iter().map(|chip| chip.label.as_str());
            let chosen: Vec<_> = chips.iter().filter(|chip| chip.chosen).collect();
            assert_eq!(chosen.len(), 1, "{:?}", labels.collect::<Vec<_>>());
            chosen[0].clone()
        };
        let unset = chosen(agent_chips(None, &choices, Some("Claude Code")));
        assert_eq!(unset.id, None);
        assert_eq!(unset.label, "Project's agent (Claude Code)");
        assert_eq!(chosen(agent_chips(Some(""), &choices, None)).id, None);
        let codex = chosen(agent_chips(Some("codex"), &choices, None));
        assert_eq!((codex.id.as_deref(), codex.label.as_str()), (Some("codex"), "Codex"));
    }

    #[test]
    fn an_agent_the_list_lacks_shows_as_unavailable() {
        let choices = [("codex".to_string(), "Codex".to_string())];
        let chips = agent_chips(Some("opencode"), &choices, None);
        let labels: Vec<_> = chips.iter().map(|chip| chip.label.as_str()).collect();
        assert_eq!(labels, ["Project's agent", "Codex", "opencode (unavailable)"]);
        assert!(chips[2].chosen);
    }

    #[test]
    fn tab_goes_round_the_fields_both_ways() {
        assert_eq!(Input::SetupCommand.after(1), Input::TeardownCommand);
        assert_eq!(Input::TeardownCommand.after(1), Input::PoolSize);
        assert_eq!(Input::SetupInputs.after(1), Input::Research);
        assert_eq!(Input::Repair.after(1), Input::Reviewers);
        assert_eq!(Input::Reviewers.after(1), Input::SetupCommand);
        assert_eq!(Input::SetupCommand.after(-1), Input::Reviewers);
    }
}
