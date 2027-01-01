//! Project settings dialog: what a project sets for the board dispatches on it (ADR-0027), kept
//! on the project in `projects.json`. Every field left empty keeps the default.

use std::sync::Arc;

use codescope_core::board::dispatch::Round;
use codescope_core::board::dispatch_settings::{
    DEFAULT_SETUP_MINUTES, DispatchSettings, PhaseAgents, REPAIR_SKILL, SkillNames, WorktreePool,
    is_reviewer, is_skill_name, reviewers_in,
};
use codescope_core::board::setup::{LEAVE_SCRIPT, SETUP_SCRIPT, TAKE_SCRIPT, TEARDOWN_SCRIPT};
use codescope_core::path_canon::paths_match;
use codescope_core::projects::Project;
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

const MOST_SETUP_MINUTES: u32 = 24 * 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Input {
    SetupCommand,
    TakeCommand,
    LeaveCommand,
    SetupMinutes,
    TeardownCommand,
    SetupInputs,
    Research,
    Implement,
    AddressReview,
    Repair,
    Reviewers,
}

const INPUTS: [Input; 11] = [
    Input::SetupCommand,
    Input::TakeCommand,
    Input::LeaveCommand,
    Input::SetupMinutes,
    Input::TeardownCommand,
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
            Input::TakeCommand => "Take command",
            Input::LeaveCommand => "Leave command",
            Input::SetupMinutes => "Stop after",
            Input::TeardownCommand => "Teardown command",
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
            | Input::TakeCommand
            | Input::LeaveCommand
            | Input::SetupMinutes
            | Input::TeardownCommand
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
            Input::SetupCommand
            | Input::TakeCommand
            | Input::LeaveCommand
            | Input::SetupMinutes
            | Input::TeardownCommand => 0,
            Input::SetupInputs => 1,
            Input::Research | Input::Implement | Input::AddressReview | Input::Repair => 3,
            Input::Reviewers => 4,
        }
    }

    fn id(self) -> &'static str {
        match self {
            Input::SetupCommand => "project-settings-setup",
            Input::TakeCommand => "project-settings-take",
            Input::LeaveCommand => "project-settings-leave",
            Input::SetupMinutes => "project-settings-setup-minutes",
            Input::TeardownCommand => "project-settings-teardown",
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

/// A worktree the project could name for its dispatches, as the dialog lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct WorktreeChoice {
    path: String,
    branch: Option<String>,
    missing: bool,
}

/// The worktrees `project` could name: its rows but the primary and those a dispatch in a new
/// worktree of its own holds, then each of `named` that has no row. `missing` tells whether a
/// folder is gone.
fn worktree_choices(
    project: &Project,
    named: &[String],
    missing: impl Fn(&str) -> bool,
) -> Vec<WorktreeChoice> {
    let is_named = |path: &str| named.iter().any(|named| paths_match(named, path));
    let rows = project.worktrees.iter().filter(|wt| {
        !wt.is_primary
            && (wt.dispatch.is_none() || wt.pool.is_some() || is_named(&wt.path))
            && !paths_match(&wt.path, &project.path)
    });
    let mut choices: Vec<WorktreeChoice> = rows
        .map(|wt| WorktreeChoice {
            path: wt.path.clone(),
            branch: wt.branch.clone(),
            missing: missing(&wt.path),
        })
        .collect();
    for path in named {
        if choices.iter().all(|choice| !paths_match(&choice.path, path)) {
            choices.push(WorktreeChoice {
                path: path.clone(),
                branch: None,
                missing: true,
            });
        }
    }
    choices
}

/// The projects `project` may reach without asking, each with its group; one that is no longer
/// there is left out.
fn reached_by(config: &ProjectsConfig, project: &Project) -> Vec<(String, String)> {
    let reached = project.may_reach.iter().filter_map(|id| config.project(id));
    reached
        .map(|to| {
            let name = match codescope_core::agent_link::group_of(config, to) {
                Some(group) => format!("{} ({group})", to.name),
                None => to.name.clone(),
            };
            (to.id.clone(), name)
        })
        .collect()
}

/// Check `path` at the end of `named`, or uncheck it.
fn toggle_worktree(named: &mut Vec<String>, path: &str) {
    match named.iter().position(|named| paths_match(named, path)) {
        Some(at) => {
            named.remove(at);
        }
        None => named.push(path.to_string()),
    }
}

pub(crate) struct ProjectSettingsDialogState {
    focus_handle: FocusHandle,
    project_id: String,
    project_name: String,
    focused: Input,
    fields: [TextField; 11],
    scroll: ScrollHandle,
    stored_commands: StoredCommands,
    pooled: bool,
    named: Vec<String>,
    choices: Vec<WorktreeChoice>,
    agents: PhaseAgents,
    agent_choices: Vec<(String, String)>,
    own_agent: Option<String>,
    /// The projects it may reach without asking, as id and name.
    may_reach: Vec<(String, String)>,
    taken_back: Vec<String>,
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
    let (command, script) = match input {
        Input::SetupCommand => ("setup", SETUP_SCRIPT),
        Input::TakeCommand => ("take", TAKE_SCRIPT),
        Input::LeaveCommand => ("leave", LEAVE_SCRIPT),
        Input::TeardownCommand => ("teardown", TEARDOWN_SCRIPT),
        _ => return Err("A skill's name is one line.".to_string()),
    };
    Err(format!(
        "The {command} command is one line: separate commands with ; or put them in {script}."
    ))
}

fn fields_of(settings: &DispatchSettings) -> [TextField; 11] {
    let text = |value: &Option<String>| {
        TextField::with_text(value.as_deref().map(one_line).unwrap_or_default())
    };
    let skills = &settings.skills;
    let inputs = settings.pool.as_ref().map(|pool| pool.setup_inputs.join(", "));
    let minutes = settings.setup_minutes.filter(|minutes| *minutes > 0);
    [
        text(&settings.setup_command),
        text(&settings.take_command),
        text(&settings.leave_command),
        TextField::with_text(minutes.map(|minutes| minutes.to_string()).unwrap_or_default()),
        text(&settings.teardown_command),
        TextField::with_text(inputs.unwrap_or_default()),
        text(&skills.research),
        text(&skills.implement),
        text(&skills.address_review),
        text(&skills.repair),
        TextField::with_text(reviewers_of(settings)),
    ]
}

/// The commands as the project kept them, which may run over several lines.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct StoredCommands {
    setup: Option<String>,
    take: Option<String>,
    leave: Option<String>,
    teardown: Option<String>,
}

impl StoredCommands {
    fn of(settings: &DispatchSettings) -> Self {
        Self {
            setup: settings.setup_command.clone(),
            take: settings.take_command.clone(),
            leave: settings.leave_command.clone(),
            teardown: settings.teardown_command.clone(),
        }
    }
}

/// The command `text` says: what was `stored` while the field still shows it on one line.
fn command_in(text: &str, stored: Option<&str>) -> Option<String> {
    let command = match stored {
        Some(stored) if text == one_line(stored) => stored.trim(),
        _ => text.trim(),
    };
    (!command.is_empty()).then(|| command.to_string())
}

/// The minutes `text` says, `None` for empty or the default; else why it can't.
fn read_minutes(text: &str) -> Result<Option<u32>, String> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(None);
    }
    let most = MOST_SETUP_MINUTES;
    match text.parse::<u32>().ok().filter(|minutes| (1..=most).contains(minutes)) {
        Some(DEFAULT_SETUP_MINUTES) => Ok(None),
        Some(minutes) => Ok(Some(minutes)),
        None => Err(format!(
            "\u{201c}{text}\u{201d} can't be the minutes the setup, take and leave may run: \
             enter a number from 1 to {most}."
        )),
    }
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

/// The pool of the `named` worktrees, in their order, with `inputs`, files and folders separated
/// by commas, when `pooled`; else why it can't be.
fn read_pool(
    pooled: bool,
    named: &[String],
    inputs: &str,
) -> Result<Option<WorktreePool>, String> {
    if !pooled {
        return Ok(None);
    }
    if named.is_empty() {
        return Err(
            "Check the worktrees its dispatches take turns in, or choose a new worktree per \
             item."
                .to_string(),
        );
    }
    let setup_inputs = inputs
        .split(',')
        .map(|input| input.trim().replace('\\', "/"))
        .filter(|input| !input.is_empty())
        .collect();
    Ok(Some(WorktreePool {
        worktrees: named.to_vec(),
        setup_inputs,
    }))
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
        let named = project.dispatch.pool.as_ref().map(|pool| pool.worktrees.clone());
        let named = named.unwrap_or_default();
        let gone = |path: &str| !std::path::Path::new(path).join(".git").exists();
        let focus_handle = cx.focus_handle();
        focus_handle.focus(window);
        self.project_settings_dialog = Some(ProjectSettingsDialogState {
            focus_handle,
            project_id: project.id.clone(),
            project_name: project.name.clone(),
            focused: Input::SetupCommand,
            fields: fields_of(&project.dispatch),
            scroll: ScrollHandle::new(),
            stored_commands: StoredCommands::of(&project.dispatch),
            pooled: project.dispatch.pool.is_some(),
            choices: worktree_choices(&project, &named, gone),
            named,
            agents: project.dispatch.agents.clone(),
            agent_choices,
            own_agent,
            may_reach: reached_by(&self.projects, &project),
            taken_back: Vec::new(),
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
        let stored = &state.stored_commands;
        let inputs = state.field(Input::SetupInputs).text();
        let pool = read_pool(state.pooled, &state.named, inputs);
        let minutes = read_minutes(state.field(Input::SetupMinutes).text());
        let read = read_settings(texts, stored.setup.as_deref());
        let take = command_in(state.field(Input::TakeCommand).text(), stored.take.as_deref());
        let leave = command_in(state.field(Input::LeaveCommand).text(), stored.leave.as_deref());
        let teardown =
            command_in(state.field(Input::TeardownCommand).text(), stored.teardown.as_deref());
        let settings = match read.and_then(|settings| Ok((settings, pool?, minutes?))) {
            Ok((settings, pool, setup_minutes)) => DispatchSettings {
                teardown_command: teardown,
                agents: state.agents.clone(),
                pool,
                take_command: take,
                leave_command: leave,
                setup_minutes,
                ..settings
            },
            Err(err) => {
                state.error = Some(err);
                cx.notify();
                return;
            }
        };
        let project_id = state.project_id.clone();
        let taken_back = state.taken_back.clone();
        let saved = ProjectsConfig::reload_and_edit(self.paths_ref().as_ref(), |config| {
            let Some(project) = config.projects.iter_mut().find(|p| p.id == project_id) else {
                return Ok(false);
            };
            let reached = project.may_reach.len();
            project.may_reach.retain(|id| !taken_back.contains(id));
            let changed = project.dispatch != settings || project.may_reach.len() != reached;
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

    fn toggle_pool_worktree(&mut self, path: &str, cx: &mut Context<Self>) {
        if let Some(state) = self.project_settings_dialog.as_mut() {
            toggle_worktree(&mut state.named, path);
            state.error = None;
            cx.notify();
        }
    }

    fn take_back_reach(&mut self, id: &str, cx: &mut Context<Self>) {
        if let Some(state) = self.project_settings_dialog.as_mut() {
            state.may_reach.retain(|(reached, _)| reached != id);
            state.taken_back.push(id.to_string());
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
                Input::SetupCommand
                | Input::TakeCommand
                | Input::LeaveCommand
                | Input::TeardownCommand => "Nothing runs",
                Input::SetupMinutes => "30",
                Input::SetupInputs => "Cargo.lock, package-lock.json",
                Input::Reviewers => "Nobody is asked",
                _ => input.default_skill(),
            };
            div()
                .id(input.id())
                .flex_1()
                .min_w_0()
                .overflow_hidden()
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
        let labelled = |input: Input| {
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
        let setup = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(heading("SETUP"))
            .child(labelled(Input::SetupCommand))
            .child(labelled(Input::TakeCommand))
            .child(labelled(Input::LeaveCommand))
            .child(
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
                            .child(Input::SetupMinutes.label()),
                    )
                    .child(div().w(px(64.0)).flex().child(input_box(Input::SetupMinutes)))
                    .child(div().text_size(px(12.0)).text_color(ink_dim).child("minutes")),
            )
            .child(hint(format!(
                "Each runs with {shell} when the default branch has no script of its own: the \
                 setup in a new worktree ({SETUP_SCRIPT}), the take each time an item takes a \
                 worktree ({TAKE_SCRIPT}), and the leave before the next item takes it and at \
                 cleanup ({LEAVE_SCRIPT}). Each stops after the minutes set here."
            )))
            .child(labelled(Input::TeardownCommand))
            .child(hint(format!(
                "Runs the same way, with no {TEARDOWN_SCRIPT} there, right before a worktree \
                 where a setup ran is removed: to stop what the setup started. It stops after 5 \
                 minutes."
            )));

        let check_row = |index: usize, choice: &WorktreeChoice| {
            let checked = state.named.iter().any(|named| paths_match(named, &choice.path));
            let path = choice.path.clone();
            let branch = match (&choice.branch, choice.missing) {
                (_, true) => "missing".to_string(),
                (Some(branch), false) => branch.clone(),
                (None, false) => "detached".to_string(),
            };
            div()
                .id(("project-settings-worktree", index))
                .flex()
                .flex_row()
                .items_center()
                .gap_2()
                .px_2()
                .py(px(3.0))
                .rounded(px(5.0))
                .cursor_pointer()
                .hover(move |style| style.bg(frost))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.toggle_pool_worktree(&path, cx);
                    }),
                )
                .child(
                    div()
                        .size(px(12.0))
                        .flex_none()
                        .rounded(px(3.0))
                        .border_1()
                        .border_color(if checked { accent } else { divider })
                        .when(checked, |check| check.bg(accent)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .truncate()
                                .text_size(px(12.0))
                                .font(theme::font_mono())
                                .text_color(if checked { ink } else { ink_dim })
                                .child(choice.path.clone()),
                        )
                        .child(
                            div()
                                .truncate()
                                .text_size(px(11.0))
                                .text_color(if choice.missing {
                                    theme::danger()
                                } else {
                                    ink_ghost
                                })
                                .child(branch),
                        ),
                )
        };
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
                    .child(mode_chip("project-settings-pool", "These worktrees", true)),
            )
            .when(state.pooled, |worktrees| {
                let rows = state.choices.iter().enumerate().map(|(i, c)| check_row(i, c));
                worktrees
                    .child(div().flex().flex_col().children(rows))
                    .when(state.choices.is_empty(), |worktrees| {
                        worktrees.child(hint(
                            "The project has no worktree to name yet: make one with git \
                             worktree add or your tooling, then open this again."
                                .to_string(),
                        ))
                    })
                    .child(
                        div()
                            .text_size(px(12.0))
                            .text_color(ink_dim)
                            .child(Input::SetupInputs.label()),
                    )
                    .child(input_box(Input::SetupInputs))
                    .child(hint(
                        "Dispatches take turns in the checked worktrees, in the order you \
                         checked them: a round takes a free one, or waits for one. A worktree \
                         stays busy while a tab you opened or a Claude Code you started is on \
                         it. The setup runs again there only when it changed, or one of these \
                         files or folders did."
                            .to_string(),
                    ))
            });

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

        let reach_row = |(id, name): &(String, String)| {
            let id = id.clone();
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap_3()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(px(13.0))
                        .text_color(ink)
                        .child(name.clone()),
                )
                .child(
                    div()
                        .id(SharedString::from(format!("project-settings-reach-{id}")))
                        .px_2()
                        .py(px(3.0))
                        .text_size(px(12.0))
                        .text_color(ink_dim)
                        .border_1()
                        .border_color(divider)
                        .rounded(px(5.0))
                        .cursor_pointer()
                        .hover(move |s| s.bg(frost).text_color(ink))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.take_back_reach(&id, cx);
                            }),
                        )
                        .child("Ask again"),
                )
        };
        let reaches = (!state.may_reach.is_empty() || !state.taken_back.is_empty()).then(|| {
            div()
                .flex()
                .flex_col()
                .gap_2()
                .child(heading("REACHES WITHOUT ASKING"))
                .children(state.may_reach.iter().map(reach_row))
                .child(hint(
                    "The projects whose agents this project's agents may message after you picked \
                     Always allow. Ask again takes that back once you save."
                        .to_string(),
                ))
        });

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
            .child(reviewers)
            .children(reaches);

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
            let typed = crate::text_field::typed(keystroke);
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
    fn a_pool_names_the_checked_worktrees_in_the_order_they_were_checked() {
        let none: Vec<String> = Vec::new();
        assert_eq!(read_pool(false, &["D:/tool-a".into()], "Cargo.lock"), Ok(None));
        let mut named = none.clone();
        toggle_worktree(&mut named, "D:/tool-b");
        toggle_worktree(&mut named, "D:/tool-a");
        toggle_worktree(&mut named, "D:/tool-c");
        toggle_worktree(&mut named, "D:/tool-a");
        assert_eq!(named, ["D:/tool-b", "D:/tool-c"]);
        let pool = read_pool(true, &named, " Cargo.lock, ,schema\\sql ,").unwrap().unwrap();
        assert_eq!(pool.worktrees, ["D:/tool-b", "D:/tool-c"]);
        assert_eq!(pool.setup_inputs, ["Cargo.lock", "schema/sql"]);
        let err = read_pool(true, &none, "").unwrap_err();
        assert!(err.starts_with("Check the worktrees"), "{err}");
    }

    #[test]
    fn a_project_it_may_reach_shows_with_its_group_and_a_removed_one_not_at_all() {
        let mut infra = Project::new("/work/infra".into());
        infra.group_id = Some("w".into());
        let mut app = Project::new("/work/app".into());
        app.may_reach = vec!["gone".into(), infra.id.clone()];
        let group = codescope_core::ProjectGroup { id: "w".into(), name: "Work".into() };
        let config = ProjectsConfig {
            projects: vec![app.clone(), infra.clone()],
            project_groups: vec![group],
            ..Default::default()
        };
        assert_eq!(reached_by(&config, &app), [(infra.id, "infra (Work)".to_string())]);
    }

    #[test]
    fn the_list_offers_the_project_s_worktrees_that_a_new_worktree_per_item_doesn_t_hold() {
        use codescope_core::projects::Worktree;
        let mut project = Project::new("D:/repo".into());
        let row = |path: &str, branch: Option<&str>| Worktree {
            id: path.into(),
            path: path.into(),
            branch: branch.map(String::from),
            is_primary: false,
            dispatch: None,
            pool: None,
        };
        let held = codescope_core::board::dispatch::WorktreeDispatch {
            board_url: "https://github.com/users/maui1911/projects/3".into(),
            item_id: "PVTI_1".into(),
            content_id: "I_1".into(),
            kind: codescope_core::board::ItemKind::Issue,
            repository: "maui1911/CodeScope".into(),
            number: 1,
            title: "Own worktree".into(),
            url: "https://github.com/maui1911/CodeScope/issues/1".into(),
            round: Round::Research,
            trigger_at: "2026-11-30T09:00:00Z".into(),
            agent: None,
            session: None,
            findings: None,
            pull_request: None,
            review: None,
            fork: None,
            repair: None,
            forwarded: None,
            kept: None,
            linked_at: None,
        };
        project.worktrees.push(row("D:/tool-a", Some("main")));
        project.worktrees.push(Worktree {
            dispatch: Some(held),
            ..row("D:/repo.worktrees/1-own", Some("1-own"))
        });
        project.worktrees.push(row("D:/tool-b", None));
        let named = ["D:/tool-b".to_string(), "D:/tool-gone".to_string()];
        let choices = worktree_choices(&project, &named, |path| path == "D:/tool-b");
        let shown: Vec<(&str, Option<&str>, bool)> = choices
            .iter()
            .map(|c| (c.path.as_str(), c.branch.as_deref(), c.missing))
            .collect();
        assert_eq!(
            shown,
            [
                ("D:/tool-a", Some("main"), false),
                ("D:/tool-b", None, true),
                ("D:/tool-gone", None, true),
            ]
        );
    }

    #[test]
    fn the_settings_open_as_they_were_saved_with_the_take_leave_and_minutes() {
        let fresh = fields_of(&DispatchSettings::default());
        assert_eq!(fresh[Input::SetupInputs.index()].text(), "");
        assert_eq!(fresh[Input::SetupMinutes.index()].text(), "");
        let pooled = DispatchSettings {
            pool: Some(WorktreePool {
                worktrees: vec!["D:/tool-a".into()],
                setup_inputs: vec!["Cargo.lock".into(), "schema".into()],
            }),
            take_command: Some("./tool.ps1 up\n./tool.ps1 seed".into()),
            leave_command: Some("./tool.ps1 down".into()),
            setup_minutes: Some(90),
            ..DispatchSettings::default()
        };
        let fields = fields_of(&pooled);
        assert_eq!(fields[Input::SetupInputs.index()].text(), "Cargo.lock, schema");
        assert_eq!(fields[Input::TakeCommand.index()].text(), "./tool.ps1 up; ./tool.ps1 seed");
        assert_eq!(fields[Input::LeaveCommand.index()].text(), "./tool.ps1 down");
        assert_eq!(fields[Input::SetupMinutes.index()].text(), "90");
        let shown = fields[Input::TakeCommand.index()].text();
        let stored = pooled.take_command.as_deref();
        assert_eq!(command_in(shown, stored).as_deref(), stored, "kept as it was stored");
        assert_eq!(command_in("  ", stored), None);
        let pasted = pasted_line(Input::SetupInputs, "Cargo.lock\npackage-lock.json\n").unwrap();
        assert_eq!(pasted, "Cargo.lock, package-lock.json");
    }

    #[test]
    fn the_minutes_are_a_number_from_1_and_30_is_the_default() {
        assert_eq!(read_minutes(" "), Ok(None));
        assert_eq!(read_minutes("30"), Ok(None));
        assert_eq!(read_minutes(" 90 "), Ok(Some(90)));
        for bad in ["0", "half", "-5", "1441"] {
            let err = read_minutes(bad).unwrap_err();
            assert!(err.contains("enter a number from 1 to 1440"), "{bad}: {err}");
        }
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
        let fields = fields_of(&settings);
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
        let fields = fields_of(&settings);
        assert_eq!(fields[Input::Reviewers.index()].text(), "ana, acme/web");
    }

    #[test]
    fn a_command_of_several_lines_shows_on_one_line_and_stays_as_it_was() {
        let stored = "npm ci\r\n\n  npm run build\n";
        let settings = DispatchSettings {
            setup_command: Some(stored.into()),
            ..DispatchSettings::default()
        };
        let fields = fields_of(&settings);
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
        let fields = fields_of(&settings);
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
        let err = pasted_line(Input::LeaveCommand, "a\nb").unwrap_err();
        assert!(err.ends_with(&format!("{LEAVE_SCRIPT}.")), "{err}");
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
        assert_eq!(Input::SetupCommand.after(1), Input::TakeCommand);
        assert_eq!(Input::SetupMinutes.after(1), Input::TeardownCommand);
        assert_eq!(Input::TeardownCommand.after(1), Input::SetupInputs);
        assert_eq!(Input::SetupInputs.after(1), Input::Research);
        assert_eq!(Input::Repair.after(1), Input::Reviewers);
        assert_eq!(Input::Reviewers.after(1), Input::SetupCommand);
        assert_eq!(Input::SetupCommand.after(-1), Input::Reviewers);
    }
}
