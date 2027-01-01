//! Agent profile registry — Rust port of C# `AgentRegistry` + `AgentProfile`.
//!
//! Mirrors `legacy:CodeScope.Core/Services/AgentRegistry.cs` and
//! `legacy:CodeScope.Core/Models/AgentProfile.cs`. The C# build exposes
//! these via DI so views/view-models can list available agents, pick
//! the user-flagged default for "new tab", and look up by id when
//! restoring sessions. This port keeps the same shape so the eventual
//! Rust sidebar / new-session menu can consume it 1:1.
//!
//! The registry is read-only after construction. Built-in defaults
//! cover the five agents shipped in the C# build —
//! `claude`, `codex`, `opencode`, `copilot`, `pi` — plus `gemini`,
//! added in the Rust port (#324).
//!
//! For the five agents the C# build shipped, the built defaults
//! intentionally match its arrays — argv, session-id flags,
//! resume-by-id args, icons, and context-window tokens — byte for
//! byte so on-disk session records stay round-trippable between the
//! C# build and the Rust port. `gemini` is Rust-port-only (#324) and
//! has no C# counterpart to match; a C# build reading a config that
//! references it simply won't resolve the id.

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::settings::Settings;

/// One coding-agent CLI profile.
///
/// Field order and naming mirrors the C# `AgentProfile` record. The
/// JSON shape on disk uses camelCase to match the C# build's
/// `JsonSerializerOptions` (and what `projects.json` already writes).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentProfile {
    /// Stable id used in config and cross-references.
    pub id: String,

    /// Human-readable name (e.g. "Claude Code").
    pub display_name: String,

    /// Executable name resolved via PATH (e.g. "claude").
    pub command: String,

    /// Args passed when resuming an existing session (e.g. `["--continue"]`).
    #[serde(default)]
    pub resume_args: Vec<String>,

    /// Args passed when starting a brand-new session.
    #[serde(default)]
    pub new_session_args: Vec<String>,

    /// Optional CLI flag that accepts a caller-supplied session id on
    /// launch (e.g. `--session-id` for Claude Code). When `Some`,
    /// CodeScope generates a UUID per new session, passes it to the
    /// CLI with this flag, and persists it so later resumes can target
    /// that specific conversation. `None` for CLIs that don't support
    /// deterministic session ids.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id_flag: Option<String>,

    /// Args used to resume a specific session id (e.g. `["--resume"]`
    /// for Claude Code — the stored UUID is appended as the next
    /// token). Empty falls back to `resume_args`.
    #[serde(default)]
    pub resume_by_id_args: Vec<String>,

    /// Args added to every launch, new or resumed, after the args of that launch shape.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub launch_args: Vec<String>,

    /// True for the default agent picked when creating a tab without
    /// explicit selection.
    #[serde(default)]
    pub is_default: bool,

    /// Optional single-glyph icon (emoji or symbol) used by the UI to
    /// decorate sessions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,

    /// Nominal context-window capacity (in tokens) for the model this
    /// agent runs, or `0` when unknown. Drives the status-bar token
    /// progress read-out. Claude Code defaults to Opus 4.7 with the
    /// 1M-context variant in this setup, so the baked default there is
    /// 1_000_000. Users can override via settings.
    #[serde(default)]
    pub context_window_tokens: u32,
}

impl AgentProfile {
    /// Whether `command` starts Claude Code, so it takes `--permission-mode`.
    pub fn runs_claude_code(&self) -> bool {
        Path::new(self.command.trim())
            .file_stem()
            .and_then(|stem| stem.to_str())
            .is_some_and(|stem| stem.eq_ignore_ascii_case("claude"))
    }
}

/// The values Settings offers for Claude Code's `--permission-mode`.
pub const CLAUDE_PERMISSION_MODES: [&str; 5] =
    ["default", "acceptEdits", "auto", "plan", "bypassPermissions"];

/// What the user set for one agent in Settings → Agents, laid over that agent's profile.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct AgentOverride {
    /// Added to every launch of the agent, new or resumed.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    /// Claude Code's `--permission-mode`; `None` leaves Claude Code's own `defaultMode`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub permission_mode: Option<String>,
    /// Gives Claude Code the tools to reach the agents of other projects (#728).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub reach_projects: bool,
    /// Keys this build doesn't know, kept so a save doesn't drop what a newer build wrote.
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

impl AgentOverride {
    /// True when it changes nothing, so Settings can leave it out.
    pub fn is_empty(&self) -> bool {
        self.args.is_empty()
            && self.permission_mode.is_none()
            && !self.reach_projects
            && self.extra.is_empty()
    }

    fn launch_args_for(&self, profile: &AgentProfile) -> Vec<String> {
        let mode = self
            .permission_mode
            .as_deref()
            .map(str::trim)
            .filter(|mode| !mode.is_empty() && profile.runs_claude_code());
        let mode_args = mode.into_iter().flat_map(|mode| ["--permission-mode", mode]);
        profile
            .launch_args
            .iter()
            .chain(&self.args)
            .cloned()
            .chain(mode_args.map(str::to_string))
            .collect()
    }
}

/// In-memory registry backed by a list passed at construction time.
///
/// Mirrors `AgentRegistry` from the C# build. The list is cheaply
/// cloneable but is normally held by `AppShell` once and consulted on
/// demand.
#[derive(Debug, Clone)]
pub struct AgentRegistry {
    agents: Vec<AgentProfile>,
}

impl AgentRegistry {
    /// Build a registry from an explicit profile list. An empty list
    /// is technically valid — the consumer just gets no agents — but
    /// most callers should prefer [`AgentRegistry::with_built_ins`] or
    /// [`AgentRegistry::from_settings`].
    pub fn new(agents: Vec<AgentProfile>) -> Self {
        Self { agents }
    }

    /// Construct the registry with the shipped built-in defaults
    /// (claude / codex / opencode / copilot / pi / gemini). Matches
    /// the C# parameterless `new AgentRegistry()` constructor for
    /// the five legacy agents; `gemini` is a Rust-port addition
    /// (#324) with no C# counterpart.
    pub fn with_built_ins() -> Self {
        Self::new(built_in_defaults())
    }

    /// The built-ins, with `settings.agents` merged in by id and `settings.agent_overrides`
    /// laid over the result; then one profile is flagged default, see [`default_agent_id`].
    pub fn from_settings(settings: &Settings) -> Self {
        let mut agents = built_in_defaults();
        for listed in &settings.agents {
            match agents.iter_mut().find(|agent| agent.id.eq_ignore_ascii_case(&listed.id)) {
                Some(built_in) => *built_in = listed.clone(),
                None => agents.push(listed.clone()),
            }
        }
        for agent in &mut agents {
            if let Some(change) = settings.agent_override(&agent.id) {
                agent.launch_args = change.launch_args_for(agent);
            }
        }
        let mut reg = Self::new(agents);
        reg.apply_default_agent(default_agent_id(settings));
        reg
    }

    /// [`Self::from_settings`] for starting agents: one that may reach other projects also gets
    /// the MCP server in `mcp_config`, see [`crate::agent_link`].
    pub fn for_launches(settings: &Settings, mcp_config: &Path) -> Self {
        let mut reg = Self::from_settings(settings);
        for agent in &mut reg.agents {
            let reaches = settings.agent_override(&agent.id).is_some_and(|set| set.reach_projects);
            if reaches && agent.runs_claude_code() {
                agent.launch_args.push(crate::agent_link::mcp_arg(mcp_config));
            }
        }
        reg
    }

    /// Apply a `settings.default_agent` id onto the in-memory list:
    /// the matching profile is flagged default and all others are
    /// demoted. No-op when the id is empty or not present in the
    /// registry — preserves whatever `is_default` flags were already
    /// baked in (built-in defaults flag Claude; custom overrides
    /// might flag something else).
    fn apply_default_agent(&mut self, default_agent_id: &str) {
        if default_agent_id.is_empty() {
            return;
        }
        let target_idx = self
            .agents
            .iter()
            .position(|a| a.id.eq_ignore_ascii_case(default_agent_id));
        let Some(idx) = target_idx else { return };
        for (i, agent) in self.agents.iter_mut().enumerate() {
            agent.is_default = i == idx;
        }
    }

    /// All registered profiles, in registration order.
    pub fn get_all(&self) -> &[AgentProfile] {
        &self.agents
    }

    /// The first profile flagged `is_default`. Falls back to the first
    /// overall profile when no explicit default is set — same fallback
    /// rule as the C# `GetDefault()`.
    pub fn get_default(&self) -> Option<&AgentProfile> {
        self.agents
            .iter()
            .find(|a| a.is_default)
            .or_else(|| self.agents.first())
    }

    /// Look up a profile by stable id. Case-insensitive to match the
    /// `StringComparison.OrdinalIgnoreCase` used in C#.
    pub fn get_by_id(&self, id: &str) -> Option<&AgentProfile> {
        self.agents
            .iter()
            .find(|a| a.id.eq_ignore_ascii_case(id))
    }

    /// Assemble the command a remote-shell project (#323) actually
    /// runs. Returns the project's base command as-is, unless the
    /// project names an agent — then the agent's new-session
    /// invocation is appended via
    /// [`crate::projects::remote_command_with_agent`] (`<command> -t
    /// <agent>`) so the tab lands straight in the agent on the far
    /// end. Platform-neutral: the same string is used whether the tab
    /// boots through `pwsh -Command` (Windows) or is auto-typed into
    /// the login shell (macOS / Linux).
    ///
    /// An unknown / removed agent id, or an agent whose `command` is
    /// blank, degrades to the raw command — never to a broken launch.
    pub fn assemble_remote_command(&self, project: &crate::projects::Project) -> String {
        let base = project.remote_shell_command().unwrap_or_default();
        let agent_launch = project
            .remote_agent_id
            .as_deref()
            .and_then(|id| self.get_by_id(id))
            .and_then(build_new_session_auto_type);
        crate::projects::remote_command_with_agent(base, agent_launch.as_deref())
    }
}

/// `settings.default_agent`, unless the user's own `agents` list leaves that id out and flags
/// one of its profiles default: an older build, where the list replaced the built-ins, picked
/// that flagged profile.
fn default_agent_id(settings: &Settings) -> &str {
    let named = settings.default_agent.as_str();
    let listed = settings.agents.iter().any(|agent| agent.id.eq_ignore_ascii_case(named));
    match settings.agents.iter().find(|agent| agent.is_default) {
        Some(flagged) if !listed => &flagged.id,
        _ => named,
    }
}

/// Built-in profiles shipped with the app. Mirrors the C#
/// `AgentRegistry.BuildDefaults()` list 1:1 — argv, flags, icons, and
/// context-window tokens all kept identical so the Rust port behaves
/// like the C# build for the same agent binaries.
pub fn built_in_defaults() -> Vec<AgentProfile> {
    vec![
        AgentProfile {
            id: "claude".into(),
            display_name: "Claude Code".into(),
            command: "claude".into(),
            // Fresh launches: bare `claude`; Claude Code mints its own UUID
            // and the discovery layer adopts it. When we already know the
            // session id (cross-group drag, layout hydrate) we resume via
            // `claude --resume <id>` so the conversation continues instead
            // of the user landing on a fresh agent.
            resume_args: vec![],
            new_session_args: vec![],
            session_id_flag: None,
            resume_by_id_args: vec!["--resume".into()],
            launch_args: vec![],
            is_default: true,
            icon: Some("✶".into()),
            context_window_tokens: 1_000_000,
        },
        AgentProfile {
            id: "codex".into(),
            display_name: "Codex".into(),
            command: "codex".into(),
            // `codex resume` alone opens the session picker; with the
            // thread id adopted from the rollout files
            // (`agents::codex::discovery`) it resumes that thread:
            // `codex resume <id>`.
            resume_args: vec!["resume".into()],
            new_session_args: vec![],
            session_id_flag: None,
            resume_by_id_args: vec!["resume".into()],
            launch_args: vec![],
            is_default: false,
            icon: Some("◇".into()),
            context_window_tokens: 0,
        },
        AgentProfile {
            id: "opencode".into(),
            display_name: "OpenCode".into(),
            // `opencode` on every OS (#386): npm `opencode-ai`, scoop,
            // choco, Homebrew and the install script all put that name
            // on PATH, Windows included. `opencode-cli` is only the
            // sidecar the OpenCode Desktop app bundles; Desktop-only
            // users set `command` to `opencode-cli` in
            // `settings.agents`. `AgentId::from_str` accepts both names.
            command: "opencode".into(),
            // `opencode -c` (= `--continue`) resumes the most recent
            // session in the cwd. `opencode --session <id>` (= `-s <id>`)
            // resumes a specific id; we adopt that id from the
            // message-file watcher once OpenCode has written its first
            // assistant turn. SessionIdFlag stays None — OpenCode mints
            // its own ids and doesn't accept caller-minted.
            resume_args: vec!["--continue".into()],
            new_session_args: vec![],
            session_id_flag: None,
            resume_by_id_args: vec!["--session".into()],
            launch_args: vec![],
            is_default: false,
            icon: Some("◈".into()),
            context_window_tokens: 0,
        },
        AgentProfile {
            id: "copilot".into(),
            display_name: "Copilot CLI".into(),
            command: "copilot".into(),
            // `copilot --continue` resumes the most recent session.
            // `copilot --resume=<id>` resumes a specific session by
            // UUID / name / id-prefix. The `=` suffix on the last
            // resume_by_id_args entry tells SessionManager to concat
            // the id directly (Copilot's optional-value flag requires
            // `=` syntax, not a space). SessionIdFlag stays None —
            // Copilot mints its own ids; callers don't supply them.
            resume_args: vec!["--continue".into()],
            new_session_args: vec![],
            session_id_flag: None,
            resume_by_id_args: vec!["--resume=".into()],
            launch_args: vec![],
            is_default: false,
            icon: Some("⊛".into()),
            context_window_tokens: 0,
        },
        AgentProfile {
            id: "pi".into(),
            display_name: "Pi".into(),
            command: "pi".into(),
            // Fresh launches: bare `pi`. Pi mints its own UUID + writes
            // a session-jsonl whose header carries the cwd, which the
            // discovery layer matches to adopt the id. Resume-by-id:
            // `pi --session <uuid>` — Pi resolves the latest session
            // file with that UUID suffix anywhere under
            // `~/.pi/agent/sessions/`. Continue-most-recent: `pi -c`
            // (used as the bare resume_args fallback when we don't
            // have a stored id). SessionIdFlag stays None — Pi doesn't
            // accept caller-minted ids on launch.
            resume_args: vec!["-c".into()],
            new_session_args: vec![],
            session_id_flag: None,
            resume_by_id_args: vec!["--session".into()],
            launch_args: vec![],
            is_default: false,
            icon: Some("π".into()),
            context_window_tokens: 0,
        },
        AgentProfile {
            id: "gemini".into(),
            display_name: "Gemini CLI".into(),
            command: "gemini".into(),
            // Fresh launches: bare `gemini` (#324). Resume-by-id:
            // `gemini --resume <uuid>` looks the full `sessionId` up
            // among the current project's chats; the id is adopted
            // from those chat files (`agents::gemini::discovery`).
            // Without an id the relaunch stays a bare `gemini`.
            resume_args: vec![],
            new_session_args: vec![],
            session_id_flag: None,
            resume_by_id_args: vec!["--resume".into()],
            launch_args: vec![],
            is_default: false,
            icon: Some("✦".into()),
            // Gemini CLI defaults to Gemini 2.5 Pro, whose standard
            // context window is 1M tokens.
            context_window_tokens: 1_000_000,
        },
    ]
}

/// Build the auto-type command string used to (re)attach a terminal
/// session to a previously-running agent conversation. Mirrors C#
/// `SessionManager.CreateAgentSession` resume branch + `JoinResumeByIdArgs`
/// (see `legacy:CodeScope.Core/Services/SessionManager.cs`).
///
/// Resolution table:
///
/// 1. `agent_session_id = Some(id)` AND `resume_by_id_args` non-empty
///    → `[command, resume_by_id_args[0..n-1]..,
///        resume_by_id_args[last] + id_suffix]`
///    where the last token is concat'd with the id without a space
///    when it ends with `=` (Copilot's `--resume=<id>` shape) and
///    appended as a separate argv element otherwise (Claude's
///    `--resume <id>`, OpenCode's `--session <id>`, Pi's
///    `--session <id>`).
/// 2. Otherwise (no known id, or the profile has no resume-by-id
///    flow) → `[command, resume_args...]`. Empty `resume_args` yields
///    just the bare `command` — matches C# `CreateAgentSession` with
///    `resume = true` and an empty `ResumeArgs`.
///
/// Both shapes end with `launch_args`. Tokens are joined with single
/// spaces. The result is intended for `auto_type` in a PowerShell
/// prompt, exactly like the C# build.
pub fn build_resume_auto_type(
    profile: &AgentProfile,
    agent_session_id: Option<&str>,
) -> Option<String> {
    if profile.command.is_empty() {
        return None;
    }

    let id_for_resume = agent_session_id
        .map(str::trim)
        .filter(|s| !s.is_empty());

    if let Some(id) = id_for_resume
        && !profile.resume_by_id_args.is_empty() {
            let mut argv: Vec<String> = Vec::with_capacity(
                2 + profile.resume_by_id_args.len() + profile.launch_args.len(),
            );
            argv.push(profile.command.clone());
            let last_idx = profile.resume_by_id_args.len() - 1;
            for (i, token) in profile.resume_by_id_args.iter().enumerate() {
                if i == last_idx && token.ends_with('=') {
                    // Copilot's optional-value flag — `--resume=<id>`
                    // requires no space between flag and value.
                    argv.push(format!("{token}{id}"));
                } else if i == last_idx {
                    argv.push(token.clone());
                    argv.push(id.to_string());
                } else {
                    argv.push(token.clone());
                }
            }
            argv.extend(profile.launch_args.iter().cloned());
            return Some(argv.join(" "));
        }
        // Fall through to resume_args — the profile has no per-id
        // resume verb, so the best we can do is "continue most
        // recent" or just re-launch.

    let mut argv: Vec<String> =
        Vec::with_capacity(1 + profile.resume_args.len() + profile.launch_args.len());
    argv.push(profile.command.clone());
    argv.extend(profile.resume_args.iter().cloned());
    argv.extend(profile.launch_args.iter().cloned());
    Some(argv.join(" "))
}

/// A session id safe to type into a shell: UUID-shaped (ASCII alphanumerics and dashes, at most
/// 64). Ids come from files any process can write, and resume lines are typed at a prompt.
pub fn is_plain_session_id(id: &str) -> bool {
    (1..=64).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

/// Build the auto-type command string used to launch a brand-new
/// session for `profile`. Mirrors C#
/// `SessionManager.CreateAgentSession` with `resume = false`:
/// `[command, new_session_args..., launch_args...]` joined by single
/// spaces.
///
/// Returns `None` when `profile.command` is empty — defensive against
/// a hand-edited `settings.json` so callers can fall back to a plain
/// shell instead of emitting a leading-space argv.
///
/// Shared helper called from every new-session entry point (the
/// sidebar's double-click handler, `AppShell::default_agent_auto_type`,
/// the worktree menu's `New session ▸` parent row in
/// `Sidebar::build_new_session_parent_row`, and the per-agent rows in
/// `Sidebar::render_new_session_submenu`) so they can't drift out of
/// sync.
pub fn build_new_session_auto_type(profile: &AgentProfile) -> Option<String> {
    // Trim before the emptiness check so a whitespace-only `command`
    // (e.g. `"   "` from a hand-edited `settings.json`) also returns
    // `None` instead of auto-typing junk like `"   --init"`. Accidental
    // leading/trailing spaces around the command don't get typed
    // either — we emit the trimmed token, not the raw field.
    let command = profile.command.trim();
    if command.is_empty() {
        return None;
    }
    let mut argv: Vec<String> =
        Vec::with_capacity(1 + profile.new_session_args.len() + profile.launch_args.len());
    argv.push(command.to_string());
    argv.extend(profile.new_session_args.iter().cloned());
    argv.extend(profile.launch_args.iter().cloned());
    Some(argv.join(" "))
}

// ─── Tests ──────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn assemble_remote_command_appends_selected_agent() {
        let reg = AgentRegistry::with_built_ins();
        let p = crate::projects::Project::new_remote_shell(
            "dev".into(),
            "ssh dev".into(),
            Some("claude".into()),
        );
        assert_eq!(
            reg.assemble_remote_command(&p),
            "ssh dev -t '$SHELL -lic \"claude\"'"
        );
    }

    #[test]
    fn assemble_remote_command_without_agent_is_raw() {
        let reg = AgentRegistry::with_built_ins();
        let p = crate::projects::Project::new_remote_shell("dev".into(), "ssh dev".into(), None);
        assert_eq!(reg.assemble_remote_command(&p), "ssh dev");
    }

    #[test]
    fn assemble_remote_command_unknown_agent_degrades_to_raw() {
        let reg = AgentRegistry::with_built_ins();
        let p = crate::projects::Project::new_remote_shell(
            "dev".into(),
            "ssh dev".into(),
            Some("no-such-agent".into()),
        );
        assert_eq!(reg.assemble_remote_command(&p), "ssh dev");
    }

    #[test]
    fn built_in_defaults_cover_all_built_in_agents() {
        let defaults = built_in_defaults();
        let ids: Vec<&str> = defaults.iter().map(|a| a.id.as_str()).collect();
        assert_eq!(ids, vec!["claude", "codex", "opencode", "copilot", "pi", "gemini"]);
    }

    #[test]
    fn get_default_returns_claude_for_built_ins() {
        let reg = AgentRegistry::with_built_ins();
        let def = reg.get_default().expect("default present");
        assert_eq!(def.id, "claude");
        assert!(def.is_default);
    }

    #[test]
    fn get_default_falls_back_to_first_when_no_is_default_flag() {
        let reg = AgentRegistry::new(vec![
            AgentProfile {
                id: "alpha".into(),
                display_name: "Alpha".into(),
                command: "alpha".into(),
                resume_args: vec![],
                new_session_args: vec![],
                session_id_flag: None,
                resume_by_id_args: vec![],
                launch_args: vec![],
                is_default: false,
                icon: None,
                context_window_tokens: 0,
            },
            AgentProfile {
                id: "beta".into(),
                display_name: "Beta".into(),
                command: "beta".into(),
                resume_args: vec![],
                new_session_args: vec![],
                session_id_flag: None,
                resume_by_id_args: vec![],
                launch_args: vec![],
                is_default: false,
                icon: None,
                context_window_tokens: 0,
            },
        ]);
        assert_eq!(reg.get_default().unwrap().id, "alpha");
    }

    #[test]
    fn get_default_none_when_empty() {
        let reg = AgentRegistry::new(vec![]);
        assert!(reg.get_default().is_none());
    }

    #[test]
    fn get_by_id_is_case_insensitive() {
        let reg = AgentRegistry::with_built_ins();
        assert_eq!(reg.get_by_id("claude").unwrap().id, "claude");
        assert_eq!(reg.get_by_id("CLAUDE").unwrap().id, "claude");
        assert_eq!(reg.get_by_id("Codex").unwrap().id, "codex");
        assert_eq!(reg.get_by_id("PI").unwrap().id, "pi");
        assert_eq!(reg.get_by_id("Gemini").unwrap().id, "gemini");
        assert!(reg.get_by_id("bard").is_none());
    }

    #[test]
    fn claude_default_has_1m_context_window() {
        let reg = AgentRegistry::with_built_ins();
        let claude = reg.get_by_id("claude").unwrap();
        assert_eq!(claude.context_window_tokens, 1_000_000);
        assert_eq!(claude.resume_by_id_args, vec!["--resume".to_string()]);
    }

    #[test]
    fn copilot_resume_by_id_uses_equals_suffix() {
        let reg = AgentRegistry::with_built_ins();
        let copilot = reg.get_by_id("copilot").unwrap();
        assert_eq!(copilot.resume_by_id_args, vec!["--resume=".to_string()]);
        assert_eq!(copilot.resume_args, vec!["--continue".to_string()]);
    }

    #[test]
    fn from_settings_returns_built_ins_when_empty() {
        let settings = Settings::default();
        let reg = AgentRegistry::from_settings(&settings);
        assert_eq!(reg.get_all().len(), built_in_defaults().len());
        assert_eq!(reg.get_default().unwrap().id, "claude");
    }

    #[test]
    fn a_listed_profile_with_a_new_id_is_a_custom_agent_next_to_the_built_ins() {
        let settings = Settings {
            agents: vec![custom("custom", "custom-cli", true)],
            ..Default::default()
        };
        let reg = AgentRegistry::from_settings(&settings);
        let ids: Vec<&str> = reg.get_all().iter().map(|a| a.id.as_str()).collect();
        assert_eq!(ids, ["claude", "codex", "opencode", "copilot", "pi", "gemini", "custom"]);
        assert_eq!(reg.get_by_id("codex"), Some(&registry_profile("codex")));
    }

    #[test]
    fn a_listed_profile_with_a_built_in_id_replaces_that_built_in() {
        let mut codex = registry_profile("codex");
        codex.command = "codex-nightly".into();
        let settings = Settings { agents: vec![codex.clone()], ..Default::default() };
        let reg = AgentRegistry::from_settings(&settings);
        assert_eq!(reg.get_all().len(), built_in_defaults().len());
        assert_eq!(reg.get_by_id("codex").unwrap().command, "codex-nightly");
        assert_eq!(reg.get_all()[1].id, "codex");
    }

    #[test]
    fn only_a_claude_code_that_may_reach_other_projects_starts_with_the_server() {
        let mut settings = Settings::default();
        let reaches = || AgentOverride { reach_projects: true, ..Default::default() };
        settings.set_agent_override("claude", reaches());
        settings.set_agent_override("codex", reaches());
        let reg = AgentRegistry::for_launches(&settings, Path::new("/state/mcp.json"));
        let claude = reg.get_by_id("claude").unwrap();
        assert_eq!(claude.launch_args, ["'--mcp-config=/state/mcp.json'"]);
        assert!(reg.get_by_id("codex").unwrap().launch_args.is_empty());

        settings.set_agent_override("claude", AgentOverride::default());
        let reg = AgentRegistry::for_launches(&settings, Path::new("/state/mcp.json"));
        assert!(reg.get_by_id("claude").unwrap().launch_args.is_empty());
    }

    #[test]
    fn an_override_adds_its_arguments_to_that_agent_only() {
        let mut settings = Settings::default();
        settings.set_agent_override(
            "claude",
            AgentOverride {
                args: vec!["--model".into(), "opus".into()],
                permission_mode: Some("auto".into()),
                ..Default::default()
            },
        );
        let reg = AgentRegistry::from_settings(&settings);
        let claude = reg.get_by_id("claude").unwrap();
        assert_eq!(claude.launch_args, ["--model", "opus", "--permission-mode", "auto"]);
        let mut rest = claude.clone();
        rest.launch_args.clear();
        assert_eq!(rest, registry_profile("claude"));
        assert_eq!(reg.get_by_id("codex").unwrap(), &registry_profile("codex"));
    }

    #[test]
    fn an_override_key_matches_its_agent_in_any_case() {
        let mut settings = Settings::default();
        settings.agent_overrides.insert(
            "CLAUDE".into(),
            AgentOverride { permission_mode: Some("plan".into()), ..Default::default() },
        );
        let reg = AgentRegistry::from_settings(&settings);
        assert_eq!(reg.get_by_id("claude").unwrap().launch_args, ["--permission-mode", "plan"]);
    }

    #[test]
    fn the_permission_mode_is_left_out_for_an_agent_that_is_not_claude_code() {
        let mut settings = Settings::default();
        settings.set_agent_override(
            "codex",
            AgentOverride {
                args: vec!["--full-auto".into()],
                permission_mode: Some("auto".into()),
                ..Default::default()
            },
        );
        let reg = AgentRegistry::from_settings(&settings);
        assert_eq!(reg.get_by_id("codex").unwrap().launch_args, ["--full-auto"]);
    }

    #[test]
    fn a_custom_agent_takes_an_override_and_the_mode_when_it_runs_claude_code() {
        let settings = Settings {
            agents: vec![custom("claude-work", r"C:\Tools\Claude.EXE", false)],
            agent_overrides: [(
                "claude-work".to_string(),
                AgentOverride { permission_mode: Some("acceptEdits".into()), ..Default::default() },
            )]
            .into(),
            ..Default::default()
        };
        let reg = AgentRegistry::from_settings(&settings);
        assert_eq!(
            reg.get_by_id("claude-work").unwrap().launch_args,
            ["--permission-mode", "acceptEdits"]
        );
    }

    #[test]
    fn a_blank_permission_mode_adds_no_flag() {
        let mut settings = Settings::default();
        settings.set_agent_override(
            "claude",
            AgentOverride { permission_mode: Some("  ".into()), ..Default::default() },
        );
        let reg = AgentRegistry::from_settings(&settings);
        assert!(reg.get_by_id("claude").unwrap().launch_args.is_empty());
    }

    #[test]
    fn the_old_full_list_loads_to_the_same_profiles_and_default() {
        let json = r#"{
          "defaultAgent": "claude",
          "agents": [
            { "id": "claude", "displayName": "Claude Code", "command": "claude",
              "resumeArgs": ["--permission-mode", "auto"],
              "newSessionArgs": ["--permission-mode", "auto"],
              "resumeByIdArgs": ["--permission-mode", "auto", "--resume"],
              "isDefault": true, "icon": "✶", "contextWindowTokens": 1000000 },
            { "id": "codex", "displayName": "Codex", "command": "codex",
              "resumeArgs": ["resume"], "newSessionArgs": [], "resumeByIdArgs": ["resume"],
              "isDefault": false, "icon": "◇", "contextWindowTokens": 0 },
            { "id": "opencode", "displayName": "OpenCode", "command": "opencode",
              "resumeArgs": ["--continue"], "newSessionArgs": [],
              "resumeByIdArgs": ["--session"], "isDefault": false, "icon": "◈",
              "contextWindowTokens": 0 },
            { "id": "copilot", "displayName": "Copilot CLI", "command": "copilot",
              "resumeArgs": ["--continue"], "newSessionArgs": [],
              "resumeByIdArgs": ["--resume="], "isDefault": false, "icon": "⊛",
              "contextWindowTokens": 0 },
            { "id": "pi", "displayName": "Pi", "command": "pi", "resumeArgs": ["-c"],
              "newSessionArgs": [], "resumeByIdArgs": ["--session"], "isDefault": false,
              "icon": "π", "contextWindowTokens": 0 },
            { "id": "gemini", "displayName": "Gemini CLI", "command": "gemini",
              "resumeArgs": [], "newSessionArgs": [], "resumeByIdArgs": ["--resume"],
              "isDefault": false, "icon": "✦", "contextWindowTokens": 1000000 }
          ]
        }"#;
        let settings: Settings = serde_json::from_str(json).unwrap();
        let reg = AgentRegistry::from_settings(&settings);
        assert_eq!(reg.get_all(), settings.agents.as_slice());
        let claude = reg.get_default().unwrap();
        assert_eq!(claude.id, "claude");
        assert_eq!(
            build_new_session_auto_type(claude),
            Some("claude --permission-mode auto".into())
        );
        assert_eq!(
            build_resume_auto_type(claude, Some("abc")),
            Some("claude --permission-mode auto --resume abc".into())
        );
    }

    #[test]
    fn a_listed_profile_flagged_default_beats_a_default_agent_the_list_leaves_out() {
        let settings = Settings {
            agents: vec![custom("custom", "custom-cli", true)],
            ..Default::default()
        };
        assert_eq!(settings.default_agent, "claude");
        let reg = AgentRegistry::from_settings(&settings);
        assert_eq!(reg.get_default().unwrap().id, "custom");
        assert!(!reg.get_by_id("claude").unwrap().is_default);
    }

    #[test]
    fn a_default_agent_the_list_names_beats_a_flag_on_another_listed_profile() {
        let settings = Settings {
            default_agent: "second".into(),
            agents: vec![custom("first", "first-cli", true), custom("second", "second-cli", false)],
            ..Default::default()
        };
        let reg = AgentRegistry::from_settings(&settings);
        assert_eq!(reg.get_default().unwrap().id, "second");
    }

    #[test]
    fn a_default_agent_naming_a_built_in_wins_when_no_listed_profile_is_flagged() {
        let settings = Settings {
            default_agent: "codex".into(),
            agents: vec![custom("custom", "custom-cli", false)],
            ..Default::default()
        };
        let reg = AgentRegistry::from_settings(&settings);
        assert_eq!(reg.get_default().unwrap().id, "codex");
    }

    fn custom(id: &str, command: &str, is_default: bool) -> AgentProfile {
        AgentProfile {
            id: id.into(),
            display_name: id.into(),
            command: command.into(),
            resume_args: vec![],
            new_session_args: vec![],
            session_id_flag: None,
            resume_by_id_args: vec![],
            launch_args: vec![],
            is_default,
            icon: None,
            context_window_tokens: 0,
        }
    }

    #[test]
    fn from_settings_honours_default_agent_setting() {
        // `settings.default_agent = "codex"` must flip `is_default`
        // on the codex profile and demote every other built-in
        // (Claude included) so `get_default()` returns Codex without
        // the caller having to hand-edit per-profile flags.
        let settings = Settings { default_agent: "codex".into(), ..Default::default() };
        let reg = AgentRegistry::from_settings(&settings);
        let def = reg.get_default().expect("default present");
        assert_eq!(def.id, "codex");
        assert!(def.is_default);
        // Claude must have been demoted.
        let claude = reg.get_by_id("claude").unwrap();
        assert!(!claude.is_default);
    }

    #[test]
    fn from_settings_default_agent_lookup_is_case_insensitive() {
        // Hand-edited `settings.json` with `"defaultAgent": "Codex"`
        // (mixed case) still resolves — matches the lookup behaviour
        // of `get_by_id`.
        let settings = Settings { default_agent: "CODEX".into(), ..Default::default() };
        let reg = AgentRegistry::from_settings(&settings);
        assert_eq!(reg.get_default().unwrap().id, "codex");
    }

    #[test]
    fn from_settings_unknown_default_agent_leaves_built_in_flag_intact() {
        // Typos must not silently wipe the baked-in default — the
        // user should still get Claude back when they fat-finger an
        // unknown id.
        let settings = Settings { default_agent: "bard".into(), ..Default::default() };
        let reg = AgentRegistry::from_settings(&settings);
        assert_eq!(reg.get_default().unwrap().id, "claude");
    }

    #[test]
    fn from_settings_default_agent_gemini_promotes_the_new_built_in() {
        // `"defaultAgent": "gemini"` must promote the Rust-port-only
        // built-in and demote Claude, same as any C#-era agent id.
        let settings = Settings { default_agent: "gemini".into(), ..Default::default() };
        let reg = AgentRegistry::from_settings(&settings);
        let def = reg.get_default().expect("default present");
        assert_eq!(def.id, "gemini");
        assert!(def.is_default);
        assert!(!reg.get_by_id("claude").unwrap().is_default);
    }

    #[test]
    fn gemini_new_session_and_id_less_resume_are_bare_command() {
        // Without an adopted id there is nothing to resume: both shapes
        // come out as plain `gemini`.
        let profile = registry_profile("gemini");
        assert_eq!(build_new_session_auto_type(&profile), Some("gemini".into()));
        assert_eq!(build_resume_auto_type(&profile, None), Some("gemini".into()));
    }

    #[test]
    fn gemini_resume_with_id_passes_it_to_resume_flag() {
        // `gemini --resume <uuid>` resolves the session by its full
        // `sessionId` among the current project's chats.
        let profile = registry_profile("gemini");
        assert_eq!(
            build_resume_auto_type(&profile, Some("d1c96a3f-b64d-4144-a3e6-09670879c25e")),
            Some("gemini --resume d1c96a3f-b64d-4144-a3e6-09670879c25e".into()),
        );
    }

    #[test]
    fn agent_profile_serde_round_trip() {
        let profile = AgentProfile {
            id: "claude".into(),
            display_name: "Claude Code".into(),
            command: "claude".into(),
            resume_args: vec![],
            new_session_args: vec![],
            session_id_flag: None,
            resume_by_id_args: vec!["--resume".into()],
            launch_args: vec![],
            is_default: true,
            icon: Some("✶".into()),
            context_window_tokens: 1_000_000,
        };
        let json = serde_json::to_string(&profile).unwrap();
        let parsed: AgentProfile = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, profile);
    }

    #[test]
    fn agent_profile_serde_uses_camel_case() {
        let profile = AgentProfile {
            id: "claude".into(),
            display_name: "Claude Code".into(),
            command: "claude".into(),
            resume_args: vec![],
            new_session_args: vec![],
            session_id_flag: None,
            resume_by_id_args: vec!["--resume".into()],
            launch_args: vec![],
            is_default: true,
            icon: Some("✶".into()),
            context_window_tokens: 1_000_000,
        };
        let json = serde_json::to_string(&profile).unwrap();
        assert!(json.contains("\"displayName\""));
        assert!(json.contains("\"resumeByIdArgs\""));
        assert!(json.contains("\"isDefault\""));
        assert!(json.contains("\"contextWindowTokens\""));
    }

    // ─── build_resume_auto_type ────────────────────────────────────
    //
    // Covers the resume-by-explicit-id flow for every built-in
    // agent. Each test pairs a "with id" assertion against the
    // "without id" fallback so a regression in either branch is
    // caught. Mirrors the C# `SessionManager.CreateAgentSession`
    // resume branch + `JoinResumeByIdArgs`.

    fn registry_profile(id: &str) -> AgentProfile {
        AgentRegistry::with_built_ins()
            .get_by_id(id)
            .cloned()
            .expect("built-in profile present")
    }

    #[test]
    fn build_resume_auto_type_claude_with_id() {
        let profile = registry_profile("claude");
        assert_eq!(
            build_resume_auto_type(&profile, Some("abc-123")),
            Some("claude --resume abc-123".into()),
        );
    }

    #[test]
    fn build_resume_auto_type_claude_without_id_yields_bare_command() {
        // Claude's `resume_args` is empty — the bare `claude` is the
        // fallback when no specific session id is known.
        let profile = registry_profile("claude");
        assert_eq!(
            build_resume_auto_type(&profile, None),
            Some("claude".into()),
        );
    }

    #[test]
    fn build_resume_auto_type_codex_with_id_resumes_that_thread() {
        // `codex resume [SESSION_ID]` takes the thread id as a
        // positional argument (codex-cli 0.160 `codex resume --help`).
        let profile = registry_profile("codex");
        assert_eq!(
            build_resume_auto_type(&profile, Some("01a18c62-4b86-7fd3-afc0-abb45949f121")),
            Some("codex resume 01a18c62-4b86-7fd3-afc0-abb45949f121".into()),
        );
    }

    #[test]
    fn build_resume_auto_type_codex_without_id_falls_back_to_resume_args() {
        let profile = registry_profile("codex");
        assert_eq!(
            build_resume_auto_type(&profile, None),
            Some("codex resume".into()),
        );
    }

    #[test]
    fn build_resume_auto_type_copilot_with_id_concats_with_equals() {
        // Copilot's last `resume_by_id_args` entry is `"--resume="`
        // (trailing `=`). The helper must concat the id without
        // emitting an intermediate space.
        let profile = registry_profile("copilot");
        assert_eq!(
            build_resume_auto_type(&profile, Some("abc-123")),
            Some("copilot --resume=abc-123".into()),
        );
    }

    #[test]
    fn build_resume_auto_type_copilot_without_id_uses_continue() {
        let profile = registry_profile("copilot");
        assert_eq!(
            build_resume_auto_type(&profile, None),
            Some("copilot --continue".into()),
        );
    }

    #[test]
    fn build_resume_auto_type_opencode_with_id() {
        // OpenCode resumes by `--session <id>` (space-separated, no
        // trailing `=` on the flag).
        let profile = registry_profile("opencode");
        let cmd = profile.command.clone();
        assert_eq!(
            build_resume_auto_type(&profile, Some("abc-123")),
            Some(format!("{cmd} --session abc-123")),
        );
    }

    #[test]
    fn opencode_command_is_opencode_on_every_os() {
        // #386: every CLI install (npm, scoop, choco, Homebrew, the
        // install script) names the binary `opencode`, Windows
        // included. `opencode-cli` is only the Desktop app's sidecar.
        assert_eq!(registry_profile("opencode").command, "opencode");
    }

    #[test]
    fn build_resume_auto_type_opencode_without_id_uses_continue() {
        let profile = registry_profile("opencode");
        let cmd = profile.command.clone();
        assert_eq!(
            build_resume_auto_type(&profile, None),
            Some(format!("{cmd} --continue")),
        );
    }

    #[test]
    fn build_resume_auto_type_pi_with_id_uses_session_flag() {
        // The user-visible bug: `pi -c` was resuming "most recent"
        // instead of `pi --session <id>` — this test pins the
        // correct shape.
        let profile = registry_profile("pi");
        assert_eq!(
            build_resume_auto_type(&profile, Some("abc-123")),
            Some("pi --session abc-123".into()),
        );
    }

    #[test]
    fn build_resume_auto_type_pi_without_id_falls_back_to_continue() {
        let profile = registry_profile("pi");
        assert_eq!(
            build_resume_auto_type(&profile, None),
            Some("pi -c".into()),
        );
    }

    #[test]
    fn build_resume_auto_type_empty_id_treated_as_no_id() {
        // Defensive: a persisted `agent_session_id = Some("")` (or
        // whitespace) must not produce `claude --resume ` with a
        // trailing space — fall back to the no-id path instead.
        let profile = registry_profile("claude");
        assert_eq!(
            build_resume_auto_type(&profile, Some("")),
            Some("claude".into()),
        );
        assert_eq!(
            build_resume_auto_type(&profile, Some("   ")),
            Some("claude".into()),
        );
    }

    #[test]
    fn build_resume_auto_type_returns_none_when_command_empty() {
        // Defensive: a hand-edited `settings.json` with a blank
        // `command` (or a registry override that forgot to set
        // one) must not emit a leading-space argv. Returning
        // `None` lets the caller fall through to a plain shell.
        let profile = AgentProfile {
            id: "broken".into(),
            display_name: "Broken".into(),
            command: String::new(),
            resume_args: vec!["--continue".into()],
            new_session_args: vec![],
            session_id_flag: None,
            resume_by_id_args: vec!["--resume".into()],
            launch_args: vec![],
            is_default: false,
            icon: None,
            context_window_tokens: 0,
        };
        assert!(build_resume_auto_type(&profile, Some("abc")).is_none());
        assert!(build_resume_auto_type(&profile, None).is_none());
    }

    #[test]
    fn build_resume_auto_type_multi_token_resume_by_id_args_appends_id_to_last() {
        // Future-proofing for a hypothetical profile whose
        // `resume_by_id_args` is e.g. `["--resume", "--id"]` —
        // tokens are emitted in order and the id rides the last
        // one (still space-separated because the last token
        // doesn't end with `=`).
        let profile = AgentProfile {
            id: "multi".into(),
            display_name: "Multi".into(),
            command: "multi".into(),
            resume_args: vec!["--continue".into()],
            new_session_args: vec![],
            session_id_flag: None,
            resume_by_id_args: vec!["--resume".into(), "--id".into()],
            launch_args: vec![],
            is_default: false,
            icon: None,
            context_window_tokens: 0,
        };
        assert_eq!(
            build_resume_auto_type(&profile, Some("xyz")),
            Some("multi --resume --id xyz".into()),
        );
    }

    // ─── build_new_session_auto_type ───────────────────────────────
    //
    // Pins the contract every new-session entry point (sidebar
    // double-click, Ctrl+Shift+T, per-agent submenu rows) relies on:
    // `<command> [<new_session_args>...]` joined by single spaces,
    // with `None` only when `command` is empty. All five built-in
    // profiles ship empty `new_session_args` today, so the bare-
    // command shape covers each one — the custom-profile test below
    // pins the multi-arg joining shape for user-defined profiles.

    #[test]
    fn build_new_session_auto_type_claude_yields_bare_command() {
        let profile = registry_profile("claude");
        assert_eq!(
            build_new_session_auto_type(&profile),
            Some("claude".into()),
        );
    }

    #[test]
    fn build_new_session_auto_type_codex_yields_bare_command() {
        // Codex's `new_session_args` is empty — the bare `codex` is
        // the expected new-session launch (`resume_args = ["resume"]`
        // is the resume shape, not the new-session shape).
        let profile = registry_profile("codex");
        assert_eq!(
            build_new_session_auto_type(&profile),
            Some("codex".into()),
        );
    }

    #[test]
    fn build_new_session_auto_type_copilot_yields_bare_command() {
        let profile = registry_profile("copilot");
        assert_eq!(
            build_new_session_auto_type(&profile),
            Some("copilot".into()),
        );
    }

    #[test]
    fn build_new_session_auto_type_joins_custom_new_session_args() {
        // A user-defined profile with new-session args must serialise
        // as `<command> <arg1> <arg2>...` so the terminal gets a
        // single ready-to-run line.
        let profile = AgentProfile {
            id: "custom".into(),
            display_name: "Custom".into(),
            command: "my-cli".into(),
            resume_args: vec![],
            new_session_args: vec!["--init".into(), "fresh".into()],
            session_id_flag: None,
            resume_by_id_args: vec![],
            launch_args: vec![],
            is_default: true,
            icon: None,
            context_window_tokens: 0,
        };
        assert_eq!(
            build_new_session_auto_type(&profile),
            Some("my-cli --init fresh".into()),
        );
    }

    fn with_launch_args(id: &str, args: &[&str]) -> AgentProfile {
        let mut profile = registry_profile(id);
        profile.launch_args = args.iter().map(|arg| arg.to_string()).collect();
        profile
    }

    #[test]
    fn a_new_session_carries_the_launch_args_after_its_own() {
        let mut profile = with_launch_args("claude", &["--permission-mode", "auto"]);
        assert_eq!(
            build_new_session_auto_type(&profile),
            Some("claude --permission-mode auto".into())
        );
        profile.new_session_args = vec!["--verbose".into()];
        assert_eq!(
            build_new_session_auto_type(&profile),
            Some("claude --verbose --permission-mode auto".into())
        );
    }

    #[test]
    fn a_resume_by_id_carries_the_launch_args_after_the_id() {
        let claude = with_launch_args("claude", &["--permission-mode", "auto"]);
        assert_eq!(
            build_resume_auto_type(&claude, Some("abc-123")),
            Some("claude --resume abc-123 --permission-mode auto".into())
        );
        let copilot = with_launch_args("copilot", &["--allow-all-tools"]);
        assert_eq!(
            build_resume_auto_type(&copilot, Some("abc-123")),
            Some("copilot --resume=abc-123 --allow-all-tools".into())
        );
        let codex = with_launch_args("codex", &["--full-auto"]);
        assert_eq!(
            build_resume_auto_type(&codex, Some("abc-123")),
            Some("codex resume abc-123 --full-auto".into())
        );
    }

    #[test]
    fn a_resume_without_an_id_carries_the_launch_args() {
        let claude = with_launch_args("claude", &["--permission-mode", "plan"]);
        assert_eq!(
            build_resume_auto_type(&claude, None),
            Some("claude --permission-mode plan".into())
        );
        let copilot = with_launch_args("copilot", &["--allow-all-tools"]);
        assert_eq!(
            build_resume_auto_type(&copilot, None),
            Some("copilot --continue --allow-all-tools".into())
        );
    }

    #[test]
    fn settings_carry_a_permission_mode_into_new_and_resumed_claude_sessions() {
        let mut settings = Settings::default();
        settings.set_agent_override(
            "claude",
            AgentOverride { permission_mode: Some("auto".into()), ..Default::default() },
        );
        let reg = AgentRegistry::from_settings(&settings);
        let claude = reg.get_by_id("claude").unwrap();
        assert_eq!(
            build_new_session_auto_type(claude),
            Some("claude --permission-mode auto".into())
        );
        assert_eq!(
            build_resume_auto_type(claude, Some("abc")),
            Some("claude --resume abc --permission-mode auto".into())
        );
        assert_eq!(
            build_resume_auto_type(claude, None),
            Some("claude --permission-mode auto".into())
        );
    }

    #[test]
    fn launch_args_are_written_only_when_there_are_some() {
        let bare = serde_json::to_string(&registry_profile("claude")).unwrap();
        assert!(!bare.contains("launchArgs"));
        let json =
            serde_json::to_string(&with_launch_args("claude", &["--permission-mode", "auto"]))
                .unwrap();
        assert!(json.contains(r#""launchArgs":["--permission-mode","auto"]"#));
    }

    #[test]
    fn runs_claude_code_reads_the_program_name_of_the_command() {
        let mut profile = registry_profile("claude");
        assert!(profile.runs_claude_code());
        profile.command = r"C:\Program Files\Claude\claude.exe".into();
        assert!(profile.runs_claude_code());
        profile.command = "claudeflare".into();
        assert!(!profile.runs_claude_code());
        assert!(!registry_profile("codex").runs_claude_code());
    }

    #[test]
    fn build_new_session_auto_type_returns_none_when_command_empty() {
        // Defensive: a hand-edited `settings.json` with a blank
        // `command` must not emit a leading-space argv. Returning
        // `None` lets the caller fall through to a plain shell.
        let profile = AgentProfile {
            id: "broken".into(),
            display_name: "Broken".into(),
            command: String::new(),
            resume_args: vec![],
            new_session_args: vec!["--init".into()],
            session_id_flag: None,
            resume_by_id_args: vec![],
            launch_args: vec![],
            is_default: false,
            icon: None,
            context_window_tokens: 0,
        };
        assert!(build_new_session_auto_type(&profile).is_none());
    }

    #[test]
    fn build_new_session_auto_type_treats_whitespace_only_command_as_empty() {
        // A whitespace-only `command` from a hand-edited
        // `settings.json` (e.g. `"   "`) is just as broken as a
        // truly empty one — auto-typing `"    --init"` would emit
        // junk. The helper trims before the emptiness check.
        let profile = AgentProfile {
            id: "broken".into(),
            display_name: "Broken".into(),
            command: "   ".into(),
            resume_args: vec![],
            new_session_args: vec!["--init".into()],
            session_id_flag: None,
            resume_by_id_args: vec![],
            launch_args: vec![],
            is_default: false,
            icon: None,
            context_window_tokens: 0,
        };
        assert!(build_new_session_auto_type(&profile).is_none());
    }

    #[test]
    fn build_new_session_auto_type_trims_padded_command() {
        // Accidental leading/trailing spaces around a real command
        // (e.g. `" claude "` from a hand-edited `settings.json`) get
        // trimmed before joining — otherwise the auto-typed line
        // would be `" claude "` and PowerShell would fail to find
        // the executable.
        let profile = AgentProfile {
            id: "padded".into(),
            display_name: "Padded".into(),
            command: " claude ".into(),
            resume_args: vec![],
            new_session_args: vec![],
            session_id_flag: None,
            resume_by_id_args: vec![],
            launch_args: vec![],
            is_default: true,
            icon: None,
            context_window_tokens: 0,
        };
        assert_eq!(
            build_new_session_auto_type(&profile),
            Some("claude".into()),
        );
    }
}
