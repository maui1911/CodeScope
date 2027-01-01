//! Env-aware filesystem paths.
//!
//! Mirrors `NoScope.CodeScope.Core.AppPaths` in the C# build: a single
//! resolver that decides "is this dev or production?" once at startup,
//! and then every consumer asks `paths.config_file()` /
//! `paths.state_file()` instead of re-deriving paths.
//!
//! Dev mode (`CODESCOPE_DEV=1`) shifts every directory to a
//! `*.Dev`-suffixed sibling so a developer running `cargo run` doesn't
//! step on the installed build's `projects.json` or `layout.json`, and
//! `CODESCOPE_DEV=<name>` to a `*.Dev.<name>` sibling of its own. The
//! Claude telemetry tail at `~/.claude/projects/…` is shared by design
//! — two FSWatchers, no state conflict.

use std::path::{Path, PathBuf};

/// One resolved set of paths for the running process. Built once at
/// startup; clone freely (`PathBuf` is cheap and we hold maybe two of
/// them).
#[derive(Debug, Clone)]
pub struct AppPaths {
    /// `true` if the process was launched with `CODESCOPE_DEV` set to
    /// anything but empty or `0`.
    pub dev_mode: bool,
    /// The dev slot's name when `CODESCOPE_DEV` holds one rather than `1`, with every character
    /// but ASCII letters, digits, `-` and `_` turned into `-`, at most 32 long.
    pub dev_name: Option<String>,
    /// The folder name we stamp into `%APPDATA%` / `%LOCALAPPDATA%`:
    /// `CodeScope`, `CodeScope.Dev`, or `CodeScope.Dev.<dev_name>`.
    pub app_folder: String,
    /// `%APPDATA%\<app_folder>` on Windows;
    /// `~/.config/<app_folder>` on Linux;
    /// `~/Library/Application Support/<app_folder>` on macOS.
    pub config_dir: PathBuf,
    /// `%LOCALAPPDATA%\<app_folder>` on Windows;
    /// `~/.local/state/<app_folder>` on Linux;
    /// `~/Library/Application Support/<app_folder>` on macOS (no
    /// separate `state` segment — Apple's HIG treats Application
    /// Support as the canonical home for both config and state, and
    /// nothing in our codebase currently distinguishes them on mac).
    pub state_dir: PathBuf,
}

impl AppPaths {
    /// Resolve once, against the current process env. Idempotent — call
    /// from `main()` and pass the result around.
    pub fn detect() -> Self {
        let value = std::env::var_os("CODESCOPE_DEV");
        let value = value.as_deref().map(|v| v.to_string_lossy());
        Self::resolve(value.as_deref(), &config_root(), &state_root())
    }

    fn resolve(dev_value: Option<&str>, config_root: &Path, state_root: &Path) -> Self {
        let dev_mode = dev_value.is_some_and(|v| !v.is_empty() && v != "0");
        let dev_name = dev_value.filter(|v| dev_mode && *v != "1").map(slot_name);
        let app_folder = match (&dev_name, dev_mode) {
            (Some(name), _) => format!("CodeScope.Dev.{name}"),
            (None, true) => "CodeScope.Dev".to_string(),
            (None, false) => "CodeScope".to_string(),
        };
        Self {
            dev_mode,
            dev_name,
            config_dir: config_root.join(&app_folder),
            state_dir: state_root.join(&app_folder),
            app_folder,
        }
    }

    /// The marker a dev build shows in its window title and next to its wordmark: `[dev]`, or
    /// `[dev <name>]` for a named slot; `None` for the installed build.
    pub fn dev_marker(&self) -> Option<String> {
        match (&self.dev_name, self.dev_mode) {
            (Some(name), _) => Some(format!("[dev {name}]")),
            (None, true) => Some("[dev]".to_string()),
            (None, false) => None,
        }
    }

    /// `%APPDATA%\CodeScope\settings.json` (and dev equivalent).
    pub fn settings_file(&self) -> PathBuf { self.config_dir.join("settings.json") }

    /// `%APPDATA%\CodeScope\projects.json` — populated later when we
    /// port the project model.
    pub fn projects_file(&self) -> PathBuf { self.config_dir.join("projects.json") }

    /// `%LOCALAPPDATA%\CodeScope\layout.json` — tab/sidebar state.
    pub fn layout_file(&self) -> PathBuf { self.state_dir.join("layout.json") }

    /// `%LOCALAPPDATA%\CodeScope\window.json` — last window pos/size.
    pub fn window_file(&self) -> PathBuf { self.state_dir.join("window.json") }

    /// `%LOCALAPPDATA%\CodeScope\board.log` — a line for each error the board shows.
    pub fn board_log_file(&self) -> PathBuf { self.state_dir.join("board.log") }

    /// `%LOCALAPPDATA%\CodeScope\bot_hosts.json`: the paired bot hosts and their device tokens,
    /// kept per machine and per dev slot.
    pub fn bot_hosts_file(&self) -> PathBuf { self.state_dir.join("bot_hosts.json") }

    /// `%LOCALAPPDATA%\CodeScope\agent_link.json`: where this run answers the agents in its tabs.
    pub fn agent_link_file(&self) -> PathBuf { self.state_dir.join("agent_link.json") }

    /// `%LOCALAPPDATA%\CodeScope\agent_mcp.json`: what Claude Code's `--mcp-config` takes to reach
    /// the agents of other projects.
    pub fn agent_mcp_file(&self) -> PathBuf { self.state_dir.join("agent_mcp.json") }

    /// Single-instance mutex name — `Local\CodeScope.SingleInstance`
    /// (and dev equivalent). Only meaningful on Windows.
    ///
    /// The `Local\` namespace is per-logon-session, so the guard allows
    /// one instance per user/session (issue #247) rather than one per
    /// machine: a second user on the same box, or a separate RDP /
    /// fast-user-switch session, gets their own instance. (The retired
    /// C# build used `Global\`, which was system-wide; the `Local\`
    /// scope matches the stated per-session intent.)
    pub fn single_instance_mutex(&self) -> String {
        let slot = self.app_folder.strip_prefix("CodeScope").unwrap_or_default();
        format!("Local\\CodeScope.SingleInstance{slot}")
    }

    /// Make sure the config + state directories exist. Cheap;
    /// `create_dir_all` no-ops if they're already there.
    pub fn ensure_dirs(&self) -> std::io::Result<()> {
        std::fs::create_dir_all(&self.config_dir)?;
        std::fs::create_dir_all(&self.state_dir)?;
        Ok(())
    }

    /// Delete the debug logs that earlier builds left in the state folder; one that is missing
    /// or can't be deleted stays.
    pub fn remove_retired_logs(&self) {
        for name in RETIRED_LOGS {
            let _ = std::fs::remove_file(self.state_dir.join(name));
        }
    }
}

const RETIRED_LOGS: [&str; 3] =
    ["terminal-resize.log", "terminal-resize.prev.log", "window-diag.log"];

#[cfg(target_os = "windows")]
fn config_root() -> PathBuf {
    std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| home_or_temp().join("AppData").join("Roaming"))
}

#[cfg(target_os = "windows")]
fn state_root() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| home_or_temp().join("AppData").join("Local"))
}

#[cfg(target_os = "macos")]
fn config_root() -> PathBuf {
    home_or_temp().join("Library").join("Application Support")
}

#[cfg(target_os = "macos")]
fn state_root() -> PathBuf {
    home_or_temp().join("Library").join("Application Support")
}

#[cfg(all(unix, not(target_os = "macos")))]
fn config_root() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home_or_temp().join(".config"))
}

#[cfg(all(unix, not(target_os = "macos")))]
fn state_root() -> PathBuf {
    std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home_or_temp().join(".local").join("state"))
}

fn slot_name(value: &str) -> String {
    value
        .chars()
        .take(32)
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '-' })
        .collect()
}

fn home_or_temp() -> PathBuf {
    home_dir().unwrap_or_else(std::env::temp_dir)
}

/// The user's home folder: `HOME`, else `USERPROFILE`.
pub fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
}

/// Test helper: build an `AppPaths` rooted at an arbitrary directory.
/// Used by integration tests so they don't pollute the user's real
/// `%APPDATA%`.
#[doc(hidden)]
pub fn rooted_for_tests(dev_mode: bool, root: &Path) -> AppPaths {
    AppPaths::resolve(dev_mode.then_some("1"), &root.join("config"), &root.join("state"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    // We can't safely toggle CODESCOPE_DEV via std::env in unit tests
    // (process-wide mutation under parallel `cargo test`) so we cover
    // the dev-mode contract by asserting the suffix on a rooted helper
    // and the path-builder accessors against a known layout.

    #[test]
    fn dev_mode_uses_dev_suffix() {
        let dir = TempDir::new().unwrap();
        let paths = rooted_for_tests(true, dir.path());
        assert_eq!(paths.app_folder, "CodeScope.Dev");
        assert!(paths.config_dir.ends_with("CodeScope.Dev"));
        assert!(paths.state_dir.ends_with("CodeScope.Dev"));
    }

    #[test]
    fn prod_mode_uses_plain_folder() {
        let dir = TempDir::new().unwrap();
        let paths = rooted_for_tests(false, dir.path());
        assert_eq!(paths.app_folder, "CodeScope");
        assert!(paths.config_dir.ends_with("CodeScope"));
        assert!(paths.state_dir.ends_with("CodeScope"));
    }

    #[test]
    fn config_files_live_in_config_dir() {
        let dir = TempDir::new().unwrap();
        let paths = rooted_for_tests(false, dir.path());
        assert_eq!(paths.settings_file(), paths.config_dir.join("settings.json"));
        assert_eq!(paths.projects_file(), paths.config_dir.join("projects.json"));
    }

    #[test]
    fn state_files_live_in_state_dir() {
        let dir = TempDir::new().unwrap();
        let paths = rooted_for_tests(false, dir.path());
        assert_eq!(paths.layout_file(), paths.state_dir.join("layout.json"));
        assert_eq!(paths.window_file(), paths.state_dir.join("window.json"));
        assert_eq!(paths.board_log_file(), paths.state_dir.join("board.log"));
    }

    #[test]
    fn each_dev_slot_has_a_board_log_of_its_own() {
        let installed = slot(None).board_log_file();
        let dev = slot(Some("1")).board_log_file();
        let dogfood = slot(Some("dogfood")).board_log_file();
        assert_eq!(installed, Path::new("state").join("CodeScope").join("board.log"));
        assert_eq!(dev, Path::new("state").join("CodeScope.Dev").join("board.log"));
        assert_eq!(dogfood, Path::new("state").join("CodeScope.Dev.dogfood").join("board.log"));
    }

    #[test]
    fn each_dev_slot_pairs_with_bot_hosts_on_its_own() {
        let installed = slot(None).bot_hosts_file();
        let dogfood = slot(Some("dogfood")).bot_hosts_file();
        assert_eq!(installed, Path::new("state").join("CodeScope").join("bot_hosts.json"));
        assert_eq!(
            dogfood,
            Path::new("state").join("CodeScope.Dev.dogfood").join("bot_hosts.json")
        );
    }

    #[test]
    fn retired_debug_logs_are_removed_and_the_kept_logs_stay() {
        let dir = TempDir::new().unwrap();
        let paths = rooted_for_tests(false, dir.path());
        paths.ensure_dirs().unwrap();
        let retired = ["terminal-resize.log", "terminal-resize.prev.log", "window-diag.log"];
        let kept = [
            "boot.log",
            "boot.prev.log",
            "update.log",
            "crash.log",
            "board.log",
            "board.prev.log",
            "layout.json",
        ];
        for name in retired.iter().chain(&kept) {
            std::fs::write(paths.state_dir.join(name), b"x").unwrap();
        }

        paths.remove_retired_logs();

        for name in retired {
            assert!(!paths.state_dir.join(name).exists(), "{name} is still there");
        }
        for name in kept {
            assert!(paths.state_dir.join(name).exists(), "{name} was removed");
        }
    }

    #[test]
    fn removing_retired_logs_that_are_not_there_is_quiet() {
        let dir = TempDir::new().unwrap();
        let paths = rooted_for_tests(false, dir.path());
        paths.remove_retired_logs();
        paths.ensure_dirs().unwrap();
        paths.remove_retired_logs();
        assert!(paths.state_dir.is_dir());
    }

    #[test]
    fn single_instance_mutex_has_dev_suffix_in_dev_mode() {
        let dir = TempDir::new().unwrap();
        let prod = rooted_for_tests(false, dir.path());
        let dev = rooted_for_tests(true, dir.path());
        assert_eq!(prod.single_instance_mutex(), "Local\\CodeScope.SingleInstance");
        assert_eq!(dev.single_instance_mutex(), "Local\\CodeScope.SingleInstance.Dev");
    }

    #[test]
    fn ensure_dirs_creates_both_layers() {
        let dir = TempDir::new().unwrap();
        let paths = rooted_for_tests(false, dir.path());
        assert!(!paths.config_dir.exists());
        assert!(!paths.state_dir.exists());

        paths.ensure_dirs().expect("ensure_dirs succeeds on a fresh temp dir");

        assert!(paths.config_dir.is_dir());
        assert!(paths.state_dir.is_dir());
    }

    #[test]
    fn ensure_dirs_is_idempotent() {
        let dir = TempDir::new().unwrap();
        let paths = rooted_for_tests(false, dir.path());
        paths.ensure_dirs().unwrap();
        // Second call must not error even though the directories
        // already exist.
        paths.ensure_dirs().expect("ensure_dirs is idempotent");
    }

    fn slot(value: Option<&str>) -> AppPaths {
        AppPaths::resolve(value, Path::new("config"), Path::new("state"))
    }

    #[test]
    fn one_is_the_dev_slot_it_always_was() {
        let dev = slot(Some("1"));
        assert!(dev.dev_mode);
        assert_eq!(dev.dev_name, None);
        assert_eq!(dev.app_folder, "CodeScope.Dev");
        assert_eq!(dev.config_dir, Path::new("config").join("CodeScope.Dev"));
        assert_eq!(dev.state_dir, Path::new("state").join("CodeScope.Dev"));
        assert_eq!(dev.single_instance_mutex(), "Local\\CodeScope.SingleInstance.Dev");
        assert_eq!(dev.dev_marker().as_deref(), Some("[dev]"));
    }

    #[test]
    fn a_name_is_a_dev_slot_of_its_own() {
        let dogfood = slot(Some("dogfood"));
        assert!(dogfood.dev_mode);
        assert_eq!(dogfood.dev_name.as_deref(), Some("dogfood"));
        assert_eq!(dogfood.app_folder, "CodeScope.Dev.dogfood");
        assert_eq!(dogfood.config_dir, Path::new("config").join("CodeScope.Dev.dogfood"));
        assert_eq!(dogfood.state_dir, Path::new("state").join("CodeScope.Dev.dogfood"));
        assert_eq!(
            dogfood.single_instance_mutex(),
            "Local\\CodeScope.SingleInstance.Dev.dogfood"
        );
        assert_eq!(dogfood.dev_marker().as_deref(), Some("[dev dogfood]"));
    }

    #[test]
    fn a_name_keeps_only_what_a_folder_and_a_mutex_name_take() {
        assert_eq!(slot(Some("my slot/2:b\\c")).app_folder, "CodeScope.Dev.my-slot-2-b-c");
        assert_eq!(slot(Some("../up")).app_folder, "CodeScope.Dev.---up");
        assert_eq!(slot(Some("Test_run-3")).app_folder, "CodeScope.Dev.Test_run-3");
        let long = slot(Some(&"x".repeat(100)));
        assert_eq!(long.dev_name.map(|name| name.len()), Some(32));
    }

    #[test]
    fn unset_empty_or_zero_is_the_installed_build() {
        for value in [None, Some(""), Some("0")] {
            let installed = slot(value);
            assert!(!installed.dev_mode);
            assert_eq!(installed.dev_name, None);
            assert_eq!(installed.app_folder, "CodeScope");
            assert_eq!(installed.single_instance_mutex(), "Local\\CodeScope.SingleInstance");
            assert_eq!(installed.dev_marker(), None);
        }
    }

    #[test]
    fn detect_resolves_the_dev_slot_the_process_was_started_in() {
        let value = std::env::var_os("CODESCOPE_DEV");
        let value = value.as_deref().map(|v| v.to_string_lossy());
        let started_in = slot(value.as_deref());
        let detected = AppPaths::detect();
        assert_eq!(detected.app_folder, started_in.app_folder);
        assert_eq!(detected.dev_name, started_in.dev_name);
    }
}
