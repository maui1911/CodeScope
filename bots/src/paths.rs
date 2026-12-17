//! Where the bot host keeps things. `CODESCOPE_BOTS_DEV` moves everything to a slot of its own,
//! with the same name rules as the desktop's `CODESCOPE_DEV`.

use std::path::{Path, PathBuf};

/// The port the host's API listens on outside a dev slot.
pub const DEFAULT_PORT: u16 = 7341;

/// The secret store's file of the bots repo's deploy key.
pub const DEPLOY_KEY: &str = "bots-repo-key";

/// The secret store's file of the token for a bots repo over HTTPS.
pub const REPO_TOKEN: &str = "bots-repo-token";

/// The secret store's file of the servers' `bot-reader` key.
pub const READER_KEY: &str = "bot-reader-key";

/// The secret that holds the private key of the servers' `bot-actor` account.
pub const ACTOR_KEY: &str = "bot-actor-key";

/// The secret that holds the private key `ansible-playbook` logs in to the servers with.
pub const ANSIBLE_KEY: &str = "ansible-key";

/// One resolved set of the host's folders, decided once at start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostPaths {
    /// `None` for the real host, `Some("")` for `CODESCOPE_BOTS_DEV=1`, else the slot's name,
    /// cleaned the way the desktop cleans a `CODESCOPE_DEV` name.
    pub dev_slot: Option<String>,
    /// `/etc/codescope-bots`, or its dev sibling: the secret store and the host's own settings.
    pub config_dir: PathBuf,
    /// `/var/lib/codescope-bots`, or its dev sibling: the database and the bots repo clone.
    pub state_dir: PathBuf,
    /// `/run/codescope-bots`, or its dev sibling: the sockets of the host's own commands.
    pub run_dir: PathBuf,
    /// The API's port; a dev slot moves it.
    pub port: u16,
}

/// The roots the three folders live under.
#[derive(Debug, Clone)]
pub struct Roots {
    /// Holds `codescope-bots` for configuration.
    pub config: PathBuf,
    /// Holds `codescope-bots` for state.
    pub state: PathBuf,
    /// Holds `codescope-bots` for sockets.
    pub run: PathBuf,
}

impl Roots {
    /// `/etc`, `/var/lib` and `/run` on Linux; under the home folder elsewhere, where the host
    /// only runs for development and tests.
    pub fn system() -> Self {
        if cfg!(target_os = "linux") {
            Roots {
                config: PathBuf::from("/etc"),
                state: PathBuf::from("/var/lib"),
                run: PathBuf::from("/run"),
            }
        } else {
            let base = home_dir()
                .unwrap_or_else(std::env::temp_dir)
                .join(".codescope-bots-host");
            Roots {
                config: base.join("etc"),
                state: base.join("lib"),
                run: base.join("run"),
            }
        }
    }

    /// The three roots under one folder, for tests.
    pub fn under(root: &Path) -> Self {
        Roots {
            config: root.join("etc"),
            state: root.join("lib"),
            run: root.join("run"),
        }
    }
}

impl HostPaths {
    /// Resolves against `CODESCOPE_BOTS_DEV` and the system roots; `CODESCOPE_BOTS_PORT` sets
    /// the port, for two named slots that would otherwise share one.
    pub fn detect() -> anyhow::Result<Self> {
        let value = std::env::var_os("CODESCOPE_BOTS_DEV");
        let value = value.as_deref().map(|v| v.to_string_lossy());
        let mut paths = Self::resolve(value.as_deref(), &Roots::system());
        if let Some(port) = std::env::var_os("CODESCOPE_BOTS_PORT") {
            let port = port.to_string_lossy();
            paths.port = parse_port(&port).ok_or_else(|| {
                anyhow::anyhow!("CODESCOPE_BOTS_PORT takes a port from 1 to 65535, not {port:?}")
            })?;
        }
        Ok(paths)
    }

    /// Resolves against a given dev value and roots.
    pub fn resolve(dev_value: Option<&str>, roots: &Roots) -> Self {
        let dev_slot = match dev_value {
            None | Some("") | Some("0") => None,
            Some("1") => Some(String::new()),
            Some(name) => Some(slot_name(name)),
        };
        let folder = match &dev_slot {
            None => "codescope-bots".to_string(),
            Some(name) if name.is_empty() => "codescope-bots.dev".to_string(),
            Some(name) => format!("codescope-bots.dev.{name}"),
        };
        let port = match &dev_slot {
            None => DEFAULT_PORT,
            Some(name) => dev_port(name),
        };
        HostPaths {
            config_dir: roots.config.join(&folder),
            state_dir: roots.state.join(&folder),
            run_dir: roots.run.join(&folder),
            dev_slot,
            port,
        }
    }

    /// The host's database.
    pub fn database_file(&self) -> PathBuf {
        self.state_dir.join("host.db")
    }

    /// The host's clone of the bots repo.
    pub fn repo_dir(&self) -> PathBuf {
        self.state_dir.join("repo")
    }

    /// The root-only folder of named secrets, one file each.
    pub fn secrets_dir(&self) -> PathBuf {
        self.config_dir.join("secrets")
    }

    /// The SSH key the host fetches and pushes the bots repo with, when the file is there: a
    /// deploy key that can write to that repository only.
    pub fn deploy_key_file(&self) -> PathBuf {
        self.secrets_dir().join(DEPLOY_KEY)
    }

    /// How the host signs in at the bots repo's remote: the deploy key over SSH, or a token over
    /// HTTPS.
    pub fn repo_access(&self) -> crate::remote::Access {
        crate::remote::Access {
            key: self.deploy_key_file(),
            token: self.secrets_dir().join(REPO_TOKEN),
        }
    }

    /// The private key of the servers' `bot-reader` account, a secret like the others.
    pub fn reader_key_file(&self) -> PathBuf {
        self.secrets_dir().join(READER_KEY)
    }

    /// The private key of the servers' `bot-actor` account, which runs `ssh-exec` actions; a
    /// secret like the others, and never in a wake.
    pub fn actor_key_file(&self) -> PathBuf {
        self.secrets_dir().join(ACTOR_KEY)
    }

    /// The private key `ansible-playbook` logs in to the servers with.
    pub fn ansible_key_file(&self) -> PathBuf {
        self.secrets_dir().join(ANSIBLE_KEY)
    }

    /// Where the host keeps its clones of `host.json`'s `repos`, and the trees it runs from.
    pub fn repos_dir(&self) -> PathBuf {
        self.state_dir.join("repos")
    }

    /// Where the host keeps its copies of the code bots may read.
    pub fn code_dir(&self) -> PathBuf {
        self.state_dir.join("code")
    }

    /// The host keys of the servers bots may read, as `ssh` takes them.
    pub fn known_hosts_file(&self) -> PathBuf {
        self.config_dir.join("known_hosts")
    }

    /// The socket `codescope-bots attach` asks `serve` for an attached session on.
    pub fn attach_socket(&self) -> PathBuf {
        self.run_dir.join("attach.sock")
    }

    /// The folder of one wake: its sockets, its instructions, its MCP configuration, its SSH
    /// files and its exported bot folder. It goes when the wake ends.
    pub fn wake_dir(&self, wake: &str) -> PathBuf {
        self.state_dir.join("wakes").join(wake)
    }

    /// The folders the sandboxes mount, on one filesystem with the cases' own, so a wake's files
    /// move there and back.
    pub fn slots_dir(&self) -> PathBuf {
        self.state_dir.join("slots")
    }

    /// The scratch folder of one case, `/work` in its wakes; it lasts as long as the case.
    pub fn work_dir(&self, case: &str) -> PathBuf {
        self.state_dir.join("work").join(case)
    }

    /// The agent CLI's own folder for one bot on one case: its session and transcript, which
    /// no wake on another case sees.
    pub fn agent_dir(&self, backend: &str, bot: &str, case: &str) -> PathBuf {
        self.state_dir.join("agents").join(backend).join(bot).join(case)
    }

    /// Creates the folders the host writes to; on Unix only their owner may open them.
    pub fn ensure_dirs(&self) -> std::io::Result<()> {
        for dir in [&self.config_dir, &self.state_dir, &self.run_dir] {
            owner_only_dir(dir)?;
        }
        Ok(())
    }
}

#[cfg(unix)]
fn owner_only_dir(dir: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
}

#[cfg(not(unix))]
fn owner_only_dir(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)
}

fn slot_name(value: &str) -> String {
    value
        .chars()
        .take(32)
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect()
}

const NAMED_PORTS: u32 = 998;

fn dev_port(name: &str) -> u16 {
    if name.is_empty() {
        return DEFAULT_PORT + 1;
    }
    let hash = name.bytes().fold(0x811c_9dc5u32, |acc, b| {
        (acc ^ u32::from(b)).wrapping_mul(0x0100_0193)
    });
    DEFAULT_PORT + 2 + (hash % NAMED_PORTS) as u16
}

fn parse_port(text: &str) -> Option<u16> {
    text.parse::<u16>().ok().filter(|port| *port != 0)
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roots() -> Roots {
        Roots::under(Path::new("/x"))
    }

    #[test]
    fn the_real_host_uses_plain_folders_and_the_default_port() {
        for value in [None, Some(""), Some("0")] {
            let paths = HostPaths::resolve(value, &roots());
            assert_eq!(paths.dev_slot, None);
            assert_eq!(paths.state_dir, Path::new("/x/lib/codescope-bots"));
            assert_eq!(paths.port, DEFAULT_PORT);
        }
    }

    #[test]
    fn a_dev_slot_moves_every_folder_and_the_port() {
        let paths = HostPaths::resolve(Some("1"), &roots());
        assert_eq!(paths.config_dir, Path::new("/x/etc/codescope-bots.dev"));
        assert_eq!(paths.state_dir, Path::new("/x/lib/codescope-bots.dev"));
        assert_eq!(paths.run_dir, Path::new("/x/run/codescope-bots.dev"));
        assert_ne!(paths.port, DEFAULT_PORT);
    }

    #[test]
    fn a_named_slot_gets_folders_of_its_own() {
        let one = HostPaths::resolve(Some("alpha"), &roots());
        let two = HostPaths::resolve(Some("beta"), &roots());
        assert_eq!(one.state_dir, Path::new("/x/lib/codescope-bots.dev.alpha"));
        assert_ne!(one.state_dir, two.state_dir);
        assert_ne!(one.port, DEFAULT_PORT);
    }

    #[test]
    fn a_named_slot_never_takes_the_plain_slots_port() {
        let plain = HostPaths::resolve(Some("1"), &roots()).port;
        for name in ["d", "a", "dogfood", "x", "Z", "0x", "slot-1", "_"] {
            let named = HostPaths::resolve(Some(name), &roots()).port;
            assert!(named > plain, "{name}: {named}");
            assert!(u32::from(named) < u32::from(DEFAULT_PORT) + 2 + NAMED_PORTS);
        }
    }

    #[test]
    fn a_port_override_takes_a_real_port() {
        assert_eq!(parse_port("7400"), Some(7400));
        for bad in ["0", "65536", "-1", "", "port"] {
            assert_eq!(parse_port(bad), None, "{bad}");
        }
    }

    #[test]
    fn two_cases_of_a_bot_keep_their_agent_folders_apart() {
        let paths = HostPaths::resolve(None, &roots());
        let (one, two) = (
            paths.agent_dir("claude", "sentinel", "c_1"),
            paths.agent_dir("claude", "sentinel", "c_2"),
        );
        assert_ne!(one, two);
        assert!(!one.starts_with(&two) && !two.starts_with(&one));
    }

    #[test]
    fn slot_names_keep_only_safe_characters() {
        let paths = HostPaths::resolve(Some("a b/../c"), &roots());
        assert_eq!(paths.dev_slot.as_deref(), Some("a-b----c"));
        let long = "x".repeat(40);
        assert_eq!(
            HostPaths::resolve(Some(&long), &roots())
                .dev_slot
                .unwrap()
                .len(),
            32
        );
    }

    #[cfg(unix)]
    #[test]
    fn only_their_owner_can_open_the_hosts_folders() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let paths = HostPaths::resolve(None, &Roots::under(dir.path()));
        std::fs::create_dir_all(&paths.state_dir).unwrap();
        std::fs::set_permissions(&paths.state_dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        paths.ensure_dirs().unwrap();
        for folder in [&paths.config_dir, &paths.state_dir, &paths.run_dir] {
            let mode = std::fs::metadata(folder).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o700, "{}", folder.display());
        }
    }
}
