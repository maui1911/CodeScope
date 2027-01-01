//! CodeScope's side of `list_agents` and `open_agent` (#728): which tab asks, whether its project
//! may reach the other one, and which session there takes the question. See
//! [`codescope_core::agent_link`] for the way a call gets here.

use std::path::Path;
use std::time::{Duration, Instant};

use codescope_core::agent_link::{self, Call, Reply};
use codescope_core::agents::claude::live_session::{self, LiveProcess};
use codescope_core::path_canon::paths_match;
use codescope_core::{AgentId, AppPaths, Project, ProjectsConfig, process_tree};
use futures_channel::oneshot;
use gpui::{App, AsyncWindowContext, Context, SharedString, WeakEntity, Window};

use super::{AppShell, ToastAction, ToastActionKind, ToastKind};

/// How long a tab may take from its start until its agent can take a message.
const STARTS_WITHIN: Duration = Duration::from_secs(45);
const START_POLL: Duration = Duration::from_millis(500);
/// How long the question for the user stays up. Shorter than the caller waits.
const CONSENT_WITHIN: Duration = Duration::from_secs(5 * 60);

/// What the user says to a project that wants to reach another one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Consent {
    Once,
    Always,
    Denied,
}

/// An open question for the user, and the calls that wait for its answer.
struct Asked {
    toast: u64,
    from: String,
    to: String,
    waiting: Vec<oneshot::Sender<Consent>>,
}

#[derive(Default)]
pub(super) struct AgentLink {
    asked: Vec<Asked>,
}

struct Question {
    tab: String,
    call: Call,
    answer: flume::Sender<Reply>,
}

/// A project in a call: its id, and its name with its group for a person to read.
#[derive(Clone)]
struct Place {
    id: String,
    name: String,
    label: String,
    path: String,
}

impl Place {
    fn of(config: &ProjectsConfig, project: &Project) -> Self {
        let label = match agent_link::group_of(config, project) {
            Some(group) => format!("{} ({group})", project.name),
            None => project.name.clone(),
        };
        Self { id: project.id.clone(), name: project.name.clone(), label, path: project.path.clone() }
    }
}

/// A Claude Code tab, as the background needs it to find the session in it.
struct ClaudeTab {
    shell: Option<u32>,
    folder: String,
    starting: bool,
}

fn in_folder(tab: &ClaudeTab, path: &str) -> bool {
    paths_match(&tab.folder, path)
}

/// The sessions that run in `tabs`, each with its tab's index. Takes a process snapshot.
fn sessions_in(tabs: &[ClaudeTab]) -> Vec<(usize, LiveProcess)> {
    let Some(dir) = live_session::default_sessions_dir() else { return Vec::new() };
    let table = process_tree::process_table();
    tabs.iter()
        .enumerate()
        .filter_map(|(at, tab)| {
            let running = process_tree::descendants(tab.shell?, &table);
            Some((at, live_session::process_for_pids(&dir, &running, &tab.folder)?))
        })
        .collect()
}

fn closing(_: anyhow::Error) -> String {
    "CodeScope is closing.".into()
}

impl AppShell {
    /// Start answering the agents in this run's tabs. Called once from `new`.
    pub(super) fn start_agent_link(paths: &AppPaths, window: &Window, cx: &mut Context<Self>) {
        let (asked, questions) = flume::unbounded::<Question>();
        // The config first: Claude Code doesn't start on one that isn't there.
        let started = write_mcp_config(&paths.agent_mcp_file()).and_then(|()| {
            agent_link::listen(&paths.agent_link_file(), move |tab, call| {
                let (answer, answered) = flume::bounded(1);
                let _ = asked.send(Question { tab, call, answer });
                answered.recv().unwrap_or_else(|_| Reply::refused("CodeScope is closing."))
            })
        });
        if let Err(err) = started {
            eprintln!("warning: agents can't reach each other through CodeScope: {err:#}");
            return;
        }
        cx.spawn_in(window, async move |this, cx| {
            while let Ok(question) = questions.recv_async().await {
                let this = this.clone();
                cx.spawn(async move |cx| {
                    let reply = match question.call {
                        Call::ListAgents => list_agents(&this, &question.tab, cx).await,
                        Call::OpenAgent { project } => {
                            open_agent(&this, &question.tab, &project, cx).await
                        }
                    };
                    let _ = question.answer.send(reply.map_or_else(Reply::refused, Reply::done));
                })
                .detach();
            }
        })
        .detach();
    }

    /// The project of the tab that calls itself `tab`.
    fn calling_project(&self, tab: &str, cx: &App) -> Result<Place, String> {
        let session = tab
            .parse()
            .ok()
            .and_then(|id| self.tab_by_id(id))
            .map(|(group, tab)| self.groups[group].tabs[tab].session_id.as_str());
        // The shell's own copy: the sidebar's doesn't have the row of a tab that just opened.
        let holder = session.and_then(|session| {
            self.projects.projects.iter().find(|p| p.sessions.iter().any(|s| s.id == session))
        });
        let config = self.current_projects(cx);
        holder
            .and_then(|project| config.project(&project.id))
            .map(|project| Place::of(config, project))
            .ok_or_else(|| "CodeScope doesn't know which project this agent is in.".into())
    }

    /// Every tab that started Claude Code, but for the one that asks.
    fn claude_tabs(&self, asking: &str, cx: &App) -> Vec<ClaudeTab> {
        self.groups
            .iter()
            .flat_map(|group| group.tabs.iter())
            .filter(|tab| tab.agent_id == Some(AgentId::Claude) && tab.id.to_string() != asking)
            .filter_map(|tab| {
                let relaunched = self.claude_updates.relaunched_at(tab.id);
                Some(ClaudeTab {
                    shell: tab.terminal.read(cx).child_pid(),
                    folder: tab.working_directory.as_ref()?.to_string_lossy().into_owned(),
                    starting: self.claude_updates.is_restarting(tab.id)
                        || tab.spawned_instant.elapsed() < STARTS_WITHIN
                        || relaunched.is_some_and(|at| at.elapsed() < STARTS_WITHIN),
                })
            })
            .collect()
    }

    /// Ask the user whether `from` may reach `to`. A question that is already up takes this call
    /// along. Not a dialog: an Enter meant for a terminal must not answer it.
    fn ask_consent(
        &mut self,
        from: &Place,
        to: &Place,
        cx: &mut Context<Self>,
    ) -> oneshot::Receiver<Consent> {
        let (answer, answered) = oneshot::channel();
        let open = self.agent_link.asked.iter_mut().find(|a| a.from == from.id && a.to == to.id);
        if let Some(open) = open {
            open.waiting.push(answer);
            return answered;
        }
        let action = |label: &'static str, consent| ToastAction {
            label: SharedString::from(label),
            kind: ToastActionKind::AnswerReach(consent),
        };
        let title = format!("{} wants to reach {}", from.label, to.label);
        if !self.window_active_cached {
            let title = title.clone();
            cx.background_executor()
                .spawn(async move {
                    crate::idle_notifier::fire_os_notification(&title, "Answer in CodeScope.");
                })
                .detach();
        }
        let toast = self.push_actions_toast(
            ToastKind::Info,
            title,
            Some("Its agent can then send messages there. CodeScope starts one if none is open.".into()),
            vec![
                action("Allow", Consent::Once),
                action("Always allow", Consent::Always),
                action("Deny", Consent::Denied),
            ],
            cx,
        );
        self.agent_link.asked.push(Asked {
            toast,
            from: from.id.clone(),
            to: to.id.clone(),
            waiting: vec![answer],
        });
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(CONSENT_WITHIN).await;
            let _ = this.update(cx, |this, cx| this.dismiss_toast(toast, cx));
        })
        .detach();
        answered
    }

    /// Settle the question on `toast`, if it is one.
    pub(super) fn answer_reach(&mut self, toast: u64, consent: Consent, cx: &mut Context<Self>) {
        let Some(at) = self.agent_link.asked.iter().position(|asked| asked.toast == toast) else {
            return;
        };
        let asked = self.agent_link.asked.remove(at);
        if consent == Consent::Always {
            self.always_allow_reach(&asked.from, &asked.to, cx);
        }
        for waiting in asked.waiting {
            let _ = waiting.send(consent);
        }
    }

    /// Drop the questions whose toast is gone, which refuses the calls that wait for them.
    pub(super) fn drop_unanswerable_reaches(&mut self) {
        let toasts = &self.toasts;
        self.agent_link.asked.retain(|asked| toasts.iter().any(|toast| toast.id == asked.toast));
    }

    fn always_allow_reach(&mut self, from: &str, to: &str, cx: &mut Context<Self>) {
        let saved = ProjectsConfig::reload_and_edit(&self.paths, |config| {
            let Some(project) = config.projects.iter_mut().find(|p| p.id == from) else {
                return Ok(false);
            };
            let new = !project.may_reach.iter().any(|id| id == to);
            if new {
                project.may_reach.push(to.to_owned());
            }
            Ok(new)
        });
        match saved {
            Ok((config, _)) => {
                self.projects = config;
                self.mirror_projects_to_sidebar(cx);
            }
            Err(err) => self.push_toast(
                ToastKind::Err,
                "Could not keep \"Always allow\"",
                Some(format!("{err:#}").into()),
                cx,
            ),
        }
    }

    /// Start the agent of the project `to` in a tab of its own, behind the one in view.
    fn start_agent_for(
        &mut self,
        from: &Place,
        to: &Place,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let project = self.current_projects(cx).project(&to.id).cloned();
        let project = project.ok_or_else(|| format!("{} is no longer a project.", to.name))?;
        let profile = self.project_agent(&project).filter(|profile| profile.runs_claude_code());
        let Some(profile) = profile else {
            return Err(format!(
                "No session is open in {}, and its agent isn't Claude Code, the only one CodeScope \
                 can start for another agent yet.",
                to.name
            ));
        };
        let command = codescope_core::build_new_session_auto_type(&profile);
        let started = self.keeping_focus(window, cx, |this, window, cx| {
            this.spawn_tab_in(
                Some(to.path.clone().into()),
                Some(codescope_core::TabTitle::project(to.name.clone())),
                command.map(Into::into),
                Some(profile.id.into()),
                None,
                None,
                window,
                cx,
            )
        });
        if started.is_none() {
            return Err(format!("CodeScope could not open a tab in {}.", to.name));
        }
        let title = format!("Started an agent in {}", to.label);
        self.push_toast(ToastKind::Info, title, Some(format!("For {}", from.label).into()), cx);
        Ok(())
    }
}

/// The config Claude Code takes with `--mcp-config`, naming the binary that runs now.
fn write_mcp_config(file: &Path) -> anyhow::Result<()> {
    let config = agent_link::mcp_config(&std::env::current_exe()?);
    Ok(codescope_core::atomic_write::write_atomic(file, &serde_json::to_vec_pretty(&config)?)?)
}

async fn list_agents(
    this: &WeakEntity<AppShell>,
    tab: &str,
    cx: &mut AsyncWindowContext,
) -> Result<String, String> {
    let (own, places, tabs) = this
        .update(cx, |this, cx| {
            let config = this.current_projects(cx);
            let places: Vec<Place> =
                agent_link::reachable(config).map(|project| Place::of(config, project)).collect();
            (this.calling_project(tab, cx).ok(), places, this.claude_tabs(tab, cx))
        })
        .map_err(closing)?;
    let lines = cx.background_executor().spawn(async move {
        let sessions = sessions_in(&tabs);
        let line = |place: &Place| {
            let here: Vec<&LiveProcess> = sessions
                .iter()
                .filter(|(at, _)| in_folder(&tabs[*at], &place.path))
                .map(|(_, session)| session)
                .collect();
            let state = match here.iter().any(|session| session.is_idle()) {
                _ if here.is_empty() => "no session open",
                true => "open, idle",
                false => "open, busy",
            };
            let own = own.as_ref().is_some_and(|own| own.id == place.id);
            format!("- {}: {state}{}", place.label, if own { " (your own project)" } else { "" })
        };
        places.iter().map(line).collect::<Vec<_>>().join("\n")
    });
    Ok(format!("Projects, each with its group in brackets:\n{}", lines.await))
}

async fn open_agent(
    this: &WeakEntity<AppShell>,
    tab: &str,
    wanted: &str,
    cx: &mut AsyncWindowContext,
) -> Result<String, String> {
    let (from, to, allowed) = this
        .update(cx, |this, cx| {
            let from = this.calling_project(tab, cx)?;
            let config = this.current_projects(cx);
            let project = agent_link::find_project(config, wanted)?;
            let allowed = project.id == from.id
                || config.project(&from.id).is_some_and(|p| p.may_reach.contains(&project.id));
            Ok::<_, String>((from, Place::of(config, project), allowed))
        })
        .map_err(closing)??;
    if !allowed {
        let answer = this.update(cx, |this, cx| this.ask_consent(&from, &to, cx)).map_err(closing)?;
        match answer.await {
            Ok(Consent::Once | Consent::Always) => {}
            Ok(Consent::Denied) => {
                return Err(format!(
                    "The user doesn't let {} reach {}. Don't look for another way there.",
                    from.name, to.name
                ));
            }
            Err(_) => {
                return Err(format!(
                    "The user didn't answer whether {} may reach {}. Ask them before you try again.",
                    from.name, to.name
                ));
            }
        }
    }
    let asked_at = Instant::now();
    let mut started = false;
    loop {
        let tabs = this.update(cx, |this, cx| this.claude_tabs(tab, cx)).map_err(closing)?;
        let here: Vec<ClaudeTab> =
            tabs.into_iter().filter(|tab| in_folder(tab, &to.path)).collect();
        let starting = here.iter().any(|tab| tab.starting);
        let sessions = cx.background_executor().spawn(async move { sessions_in(&here) }).await;
        let sessions: Vec<LiveProcess> = sessions.into_iter().map(|(_, session)| session).collect();
        if let Some(inbox) = agent_link::session_to_ask(&sessions).and_then(|s| s.inbox.as_deref()) {
            return Ok(format!(
                "The agent of {} is at this address:\nuds:{inbox}\nSend it your message with \
                 SendMessage, with that address as `to`. Its answer comes to you as a message.",
                to.label
            ));
        }
        if !sessions.is_empty() {
            return Err(format!(
                "A session is open in {}, but its Claude Code takes no messages.",
                to.name
            ));
        }
        if started && asked_at.elapsed() >= STARTS_WITHIN || asked_at.elapsed() >= STARTS_WITHIN * 2 {
            return Err(format!(
                "CodeScope opened a tab in {}, but its agent isn't ready. It may be waiting for \
                 the user there. Tell them, and try again after.",
                to.name
            ));
        }
        if !started && !starting {
            // Nothing awaits between the look above and the tab's start but the snapshot, so look
            // again: another call may have started one meanwhile.
            started = this
                .update_in(cx, |this, window, cx| {
                    let begun = this
                        .claude_tabs(tab, cx)
                        .iter()
                        .any(|tab| tab.starting && in_folder(tab, &to.path));
                    if begun {
                        return Ok(false);
                    }
                    this.start_agent_for(&from, &to, window, cx).map(|()| true)
                })
                .map_err(closing)??;
        }
        cx.background_executor().timer(START_POLL).await;
    }
}
