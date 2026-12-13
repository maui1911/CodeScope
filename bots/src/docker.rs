//! The container per wake: `docker run` starts a wake's agent in the bot runtime image, `docker
//! kill` stops it, and a host that starts or stops removes every container of its own it finds.
//! See `security.md` §5.

use std::path::Path;

use anyhow::{Context, Result, bail};

use crate::claude::{self, Invocation};
use crate::config::HostConfig;
use crate::runner::{Agent, Launcher, Prepared, Stop};
use crate::sandbox;
use crate::store::wake_ref;

/// The image a host runs wakes in when `host.json` names none.
pub const IMAGE: &str = concat!("codescope-bots-runtime:", env!("CARGO_PKG_VERSION"));

/// The user and group a sandbox runs as when the host runs as root; otherwise the host's own.
pub const SANDBOX_USER: (u32, u32) = (10001, 10001);

/// The label that names the host a container belongs to.
pub const HOST_LABEL: &str = "codescope-bots.host";

/// The label that names the wake a container runs.
pub const WAKE_LABEL: &str = "codescope-bots.wake";

/// The most processes one sandbox may hold.
pub const PIDS: u32 = 512;

/// The memory one sandbox may use.
pub const MEMORY: &str = "2g";

/// The sandbox's `/tmp`, also its `HOME`; it goes with the container.
pub const TMP: &str = "/tmp:rw,nosuid,nodev,size=256m";

const PASSWD: &str = "passwd";
const GROUP: &str = "group";

/// Runs each wake in a container of its own, through the `docker` command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Docker {
    image: String,
    host: String,
}

impl Docker {
    /// A launcher for the host whose ID is `id`, on the image `host.json` names for `claude`.
    pub fn for_host(id: &str, host: &HostConfig) -> Result<Self> {
        let image = image_for(host)?;
        if !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') || id.is_empty() {
            bail!("the host's ID {id:?} cannot name a container");
        }
        Ok(Docker {
            image,
            host: id.to_string(),
        })
    }

    /// The image wakes run in.
    pub fn image(&self) -> &str {
        &self.image
    }

    /// The name of the container that runs `wake`; the host's ID keeps it apart from other
    /// hosts' on the machine, also when each runs in a container of its own.
    pub fn name(&self, wake: i64) -> String {
        format!("codescope-bots-{}-{}", self.host, wake_ref(wake))
    }

    /// [`Docker::run_args`] for the owner's attached session: the container starts with a
    /// terminal and runs on its own until `ended` removes it.
    pub fn attach_args(
        &self,
        wake: &Prepared,
        invocation: &Invocation,
        user: (u32, u32),
    ) -> Result<Vec<String>> {
        let mut args = self.run_args(wake, invocation, user)?;
        let Some(at) = args.iter().position(|arg| arg == "--rm") else {
            bail!("docker run's arguments have no --rm to replace");
        };
        args.splice(at..=at, ["--detach", "--interactive", "--tty"].map(String::from));
        Ok(args)
    }

    /// The arguments of `docker run` for `wake`, its agent run as `user`; secrets stay out, as
    /// names whose values `docker` takes from its own environment.
    pub fn run_args(
        &self,
        wake: &Prepared,
        invocation: &Invocation,
        (uid, gid): (u32, u32),
    ) -> Result<Vec<String>> {
        let mut args: Vec<String> = [
            "run",
            "--rm",
            "--pull",
            "never",
            "--init",
            "--log-driver",
            "none",
            "--network",
            "none",
            "--read-only",
            "--cap-drop",
            "ALL",
            "--security-opt",
            "no-new-privileges",
            "--tmpfs",
            TMP,
            "--workdir",
            "/work",
        ]
        .map(String::from)
        .into();
        args.extend([
            "--name".into(),
            self.name(wake.wake),
            "--label".into(),
            format!("{HOST_LABEL}={}", self.host),
            "--label".into(),
            format!("{WAKE_LABEL}={}", wake_ref(wake.wake)),
            "--user".into(),
            format!("{uid}:{gid}"),
            "--pids-limit".into(),
            PIDS.to_string(),
            "--memory".into(),
            MEMORY.into(),
        ]);
        for (source, target, writable) in [
            (wake.home.clone(), "/bot", false),
            (wake.work.clone(), "/work", true),
            (wake.agent.clone(), claude::CONFIG_DIR, true),
            (wake.dir.clone(), "/wake", false),
            (wake.dir.join(PASSWD), "/etc/passwd", false),
            (wake.dir.join(GROUP), "/etc/group", false),
        ] {
            args.push("--mount".into());
            args.push(bind(&source, target, writable)?);
        }
        for (name, _) in &invocation.env {
            args.extend(["--env".into(), name.clone()]);
        }
        for fixed in [
            "HOME=/tmp".to_string(),
            format!("HTTPS_PROXY={}", sandbox::PROXY_URL),
            format!("https_proxy={}", sandbox::PROXY_URL),
        ] {
            args.extend(["--env".into(), fixed]);
        }
        args.extend([
            self.image.clone(),
            sandbox::BINARY.into(),
            "sandbox".into(),
            "--".into(),
            invocation.program.clone(),
        ]);
        args.extend(invocation.args.iter().cloned());
        Ok(args)
    }

    /// Refuses an image whose Claude Code is not the one this host is built for, or whose
    /// `codescope-bots` was built from other sources than this host.
    pub fn check(&self) -> Result<()> {
        let claude = self.in_image(&["claude", "--version"])?;
        if claude.split_whitespace().next() != Some(claude::VERSION) {
            bail!(
                "the image {} runs Claude Code {:?}; this host is built for {}",
                self.image,
                claude.trim(),
                claude::VERSION
            );
        }
        let ours = self.in_image(&[sandbox::BINARY, "--version"])?;
        if ours.trim() != crate::VERSION {
            bail!(
                "the image {} holds {:?}; this host is {}: build the image from the host's commit",
                self.image,
                ours.trim(),
                crate::VERSION
            );
        }
        Ok(())
    }

    fn in_image(&self, command: &[&str]) -> Result<String> {
        let mut args = vec!["run", "--rm", "--pull", "never", "--network", "none"];
        args.push(&self.image);
        args.extend(command);
        docker(&args)
    }
}

impl Launcher for Docker {
    fn launch(&self, wake: &Prepared, invocation: &Invocation) -> Result<Agent> {
        let user = hand_over(wake)?;
        write_accounts(&wake.dir, user)?;
        let mut command = tokio::process::Command::new("docker");
        command
            .args(self.run_args(wake, invocation, user)?)
            .envs(invocation.env.iter().map(|(name, value)| (name, value)));
        let name = self.name(wake.wake);
        Agent::spawn(command, move |_, how| kill(&name, how))
    }

    fn check(&self) -> Result<()> {
        Docker::check(self)
    }

    fn ended(&self, wake: &Prepared) {
        let _ = docker(&["rm", "--force", &self.name(wake.wake)]);
    }

    fn start_attached(&self, wake: &Prepared, invocation: &Invocation) -> Result<Vec<String>> {
        let user = hand_over(wake)?;
        write_accounts(&wake.dir, user)?;
        let output = std::process::Command::new("docker")
            .args(self.attach_args(wake, invocation, user)?)
            .envs(invocation.env.iter().map(|(name, value)| (name, value)))
            .output()
            .context("running docker")?;
        if !output.status.success() {
            bail!("docker run: {}", String::from_utf8_lossy(&output.stderr).trim());
        }
        Ok(["docker", "attach", &self.name(wake.wake)].map(String::from).into())
    }

    fn wait_attached(&self, wake: &Prepared) {
        let _ = docker(&["wait", &self.name(wake.wake)]);
    }

    fn stop_leftovers(&self) -> Result<()> {
        let filter = format!("label={HOST_LABEL}={}", self.host);
        let found = docker(&["ps", "--all", "--quiet", "--filter", &filter])?;
        let ids: Vec<&str> = found.split_whitespace().collect();
        if ids.is_empty() {
            return Ok(());
        }
        let mut args = vec!["rm", "--force"];
        args.extend(&ids);
        docker(&args)?;
        eprintln!(
            "codescope-bots: removed {} wake containers of this host's",
            ids.len()
        );
        Ok(())
    }
}

/// The sandbox's `/etc/passwd`, which names its user whatever its uid: `ssh` will not start
/// for a uid without a name.
pub fn passwd((uid, gid): (u32, u32)) -> String {
    format!("root:x:0:0:root:/root:/usr/sbin/nologin\nbot:x:{uid}:{gid}:bot:/tmp:/bin/bash\n")
}

/// The sandbox's `/etc/group`, to go with [`passwd`].
pub fn group((_, gid): (u32, u32)) -> String {
    format!("root:x:0:\nbot:x:{gid}:\n")
}

fn write_accounts(dir: &Path, user: (u32, u32)) -> Result<()> {
    for (name, text) in [(PASSWD, passwd(user)), (GROUP, group(user))] {
        let path = dir.join(name);
        std::fs::write(&path, text).with_context(|| format!("writing {}", path.display()))?;
    }
    Ok(())
}

/// The image `host.json` names for `claude` wakes, or [`IMAGE`] when it names none; fails on a
/// value that is no image name.
pub fn image_for(host: &HostConfig) -> Result<String> {
    let named = host
        .backends
        .get(claude::BACKEND)
        .and_then(|backend| backend.get("image"));
    Ok(match named {
        None => IMAGE.to_string(),
        Some(serde_json::Value::String(image)) if is_image(image) => image.clone(),
        Some(other) => bail!(
            "host.json: backends.{}.image takes an image name such as {IMAGE:?}, not {other}",
            claude::BACKEND
        ),
    })
}

/// Whether `name` can only be read as an image: no option, no space, nothing a shell reads.
pub fn is_image(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 255
        && name.as_bytes()[0].is_ascii_alphanumeric()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-/:@".contains(&b))
}

fn bind(source: &Path, target: &str, writable: bool) -> Result<String> {
    let Some(source) = source.to_str().filter(|s| !s.contains([',', '"', '\n'])) else {
        bail!(
            "{} cannot be mounted: its name holds a comma, a quote or a newline",
            source.display()
        );
    };
    let mode = if writable { "" } else { ",readonly" };
    Ok(format!("type=bind,source={source},target={target}{mode}"))
}

fn docker(args: &[&str]) -> Result<String> {
    let output = std::process::Command::new("docker")
        .args(args)
        .stdin(std::process::Stdio::null())
        .output()
        .context("running docker; is it installed and is its daemon up?")?;
    if !output.status.success() {
        bail!(
            "docker {}: {}",
            args.first().unwrap_or(&""),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn kill(name: &str, how: Stop) {
    let signal = match how {
        Stop::Interrupt => "INT",
        Stop::Terminate => "TERM",
        Stop::Kill => "KILL",
    };
    let name = name.to_string();
    std::thread::spawn(move || {
        if let Err(error) = docker(&["kill", "--signal", signal, &name]) {
            eprintln!("codescope-bots: SIG{signal} to {name}: {error:#}");
        }
    });
}

/// Gives the sandbox's user the wake's folders: the user is the host's own, or, for a host that
/// runs as root, [`SANDBOX_USER`], to whom the host hands what it made for the wake.
#[cfg(unix)]
fn hand_over(wake: &Prepared) -> Result<(u32, u32)> {
    use std::os::unix::fs::{MetadataExt, lchown};

    let made = std::fs::metadata(&wake.dir)?;
    if made.uid() != 0 {
        return Ok((made.uid(), made.gid()));
    }
    let (uid, gid) = SANDBOX_USER;
    let mut folders = vec![wake.dir.clone()];
    while let Some(path) = folders.pop() {
        lchown(&path, Some(uid), Some(gid))
            .with_context(|| format!("handing {} to the sandbox", path.display()))?;
        if std::fs::symlink_metadata(&path)?.is_dir() {
            for entry in std::fs::read_dir(&path)? {
                folders.push(entry?.path());
            }
        }
    }
    for path in [&wake.work, &wake.agent] {
        lchown(path, Some(uid), Some(gid))
            .with_context(|| format!("handing {} to the sandbox", path.display()))?;
    }
    Ok(SANDBOX_USER)
}

#[cfg(not(unix))]
fn hand_over(_wake: &Prepared) -> Result<(u32, u32)> {
    bail!("a wake's sandbox is a Linux container, so wakes run on Linux only")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn docker_of(id: &str) -> Docker {
        let host: HostConfig = serde_json::from_str(r#"{ "name": "ops" }"#).unwrap();
        Docker::for_host(id, &host).unwrap()
    }

    fn prepared() -> Prepared {
        Prepared {
            wake: 7,
            case: 3,
            bot: "sentinel".into(),
            dir: PathBuf::from("/run/codescope-bots/wakes/w_7"),
            home: PathBuf::from("/run/codescope-bots/wakes/w_7/bot"),
            work: PathBuf::from("/var/lib/codescope-bots/work/c_3"),
            agent: PathBuf::from("/var/lib/codescope-bots/agents/claude/sentinel/c_3"),
        }
    }

    #[test]
    fn a_wake_runs_without_network_rights_or_secrets_on_its_command_line() {
        let docker = docker_of("h_0123456789abcdef");
        let invocation = claude::invocation(
            &claude::Session::Resume("0a1b2c3d-0000-4000-8000-000000000000".into()),
            40,
            Some("high"),
            "wake 7 on case 3",
            claude::Credential::Subscription("sk-ant-oat01-secret"),
        );
        let args = docker
            .run_args(&prepared(), &invocation, (10001, 10001))
            .unwrap();
        let joined = args.join(" ");
        assert!(!joined.contains("sk-ant-oat01-secret"));
        for expected in [
            "--rm --pull never --init",
            "--network none --read-only --cap-drop ALL --security-opt no-new-privileges",
            "--user 10001:10001",
            "--mount type=bind,source=/run/codescope-bots/wakes/w_7/bot,target=/bot,readonly",
            "--mount type=bind,source=/var/lib/codescope-bots/work/c_3,target=/work --mount",
            "target=/agent --mount",
            "--mount type=bind,source=/run/codescope-bots/wakes/w_7,target=/wake,readonly",
            "passwd,target=/etc/passwd,readonly",
            "group,target=/etc/group,readonly",
            "--env CLAUDE_CODE_OAUTH_TOKEN --env",
            "--env HTTPS_PROXY=http://127.0.0.1:8080",
            "/usr/local/bin/codescope-bots sandbox -- claude -p",
            "--effort high",
        ] {
            assert!(joined.contains(expected), "{expected:?} is not in {joined}");
        }
        assert!(args.contains(&format!("{WAKE_LABEL}=w_7")));
        assert_eq!(args.last().unwrap(), "wake 7 on case 3");
        let image = args.iter().position(|a| a == IMAGE).unwrap();
        assert_eq!(args[image + 1], sandbox::BINARY);
    }

    #[test]
    fn the_image_pins_what_the_host_is_built_for() {
        let dockerfile = include_str!("../image/Dockerfile");
        assert!(dockerfile.contains(&format!("@anthropic-ai/claude-code@{} ", claude::VERSION)));
        assert!(dockerfile.contains(&format!("--uid {} ", SANDBOX_USER.0)));
        assert!(dockerfile.contains(&format!("/codescope-bots {}\n", sandbox::BINARY)));
        assert!(!dockerfile.contains(" git"));
        let settings: serde_json::Value =
            serde_json::from_str(include_str!("../image/managed-settings.json")).unwrap();
        assert_eq!(settings["allowManagedHooksOnly"], true);
        let hooks = settings["hooks"]["PreToolUse"].as_array().unwrap();
        assert_eq!(hooks.len(), 1);
        assert_eq!(hooks[0]["matcher"], "*");
        let hook = &hooks[0]["hooks"][0];
        assert_eq!(hook["command"], sandbox::BINARY);
        assert_eq!(hook["args"], serde_json::json!(["hook", "pre-tool-use"]));
        assert_eq!(hook["onFailure"], "block");
        assert!(
            hook["timeout"].as_u64().unwrap() * 1000 > crate::hook::DEADLINE.as_millis() as u64
        );
        let ssh = include_str!("../image/ssh_config");
        assert!(ssh.contains(&format!("ProxyCommand {} connect %h %p\n", sandbox::BINARY)));
        assert!(ssh.contains("StrictHostKeyChecking yes\n"));
    }

    #[test]
    fn the_version_names_the_sources_it_was_built_from() {
        let prefix = concat!("codescope-bots ", env!("CARGO_PKG_VERSION"), " (build ");
        let build = crate::VERSION
            .strip_prefix(prefix)
            .and_then(|rest| rest.strip_suffix(')'))
            .unwrap();
        assert_eq!(build.len(), 12);
        assert!(build.bytes().all(|b| b.is_ascii_hexdigit()), "{build}");
    }

    #[test]
    fn the_sandbox_user_has_a_name_whatever_its_uid() {
        assert!(passwd((998, 997)).contains("\nbot:x:998:997:bot:/tmp:/bin/bash\n"));
        assert!(group((998, 997)).contains("\nbot:x:997:\n"));
    }

    #[test]
    fn two_hosts_on_one_machine_name_their_containers_apart() {
        let (one, two) = (docker_of("h_0000000000000001"), docker_of("h_0000000000000002"));
        assert_ne!(one.name(7), two.name(7));
        assert_eq!(one.name(7), "codescope-bots-h_0000000000000001-w_7");
        let host: HostConfig = serde_json::from_str(r#"{ "name": "ops" }"#).unwrap();
        assert!(Docker::for_host("h_1,x=y", &host).is_err());
    }

    #[test]
    fn host_json_names_the_image_or_the_host_refuses_it() {
        let named = |image: &str| {
            let host: HostConfig = serde_json::from_str(&format!(
                r#"{{ "name": "ops", "backends": {{ "claude": {{ "image": {image} }} }} }}"#
            ))
            .unwrap();
            Docker::for_host("h_1", &host).map(|docker| docker.image().to_string())
        };
        assert_eq!(
            named(r#""registry.example.com/bots/runtime:2.1.341""#).unwrap(),
            "registry.example.com/bots/runtime:2.1.341"
        );
        for refused in [r#""--privileged""#, r#""a b""#, r#""""#, "3", r#""x;rm""#] {
            assert!(named(refused).is_err(), "{refused} was taken");
        }
    }

    #[test]
    fn a_folder_whose_name_would_split_the_mount_is_refused() {
        let docker = docker_of("h_1");
        let mut wake = prepared();
        wake.work = PathBuf::from("/var/lib/work/c_3,target=/etc");
        let token = claude::Credential::Subscription("t");
        let invocation = claude::invocation(&claude::Session::New("x".into()), 1, None, "w", token);
        assert!(docker.run_args(&wake, &invocation, (1, 1)).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_root_host_hands_the_wake_over_without_following_links() {
        use std::os::unix::fs::MetadataExt;

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let wake = Prepared {
            wake: 1,
            case: 1,
            bot: "sentinel".into(),
            dir: root.join("wake"),
            home: root.join("wake/bot"),
            work: root.join("work"),
            agent: root.join("agent"),
        };
        for folder in [&wake.home, &wake.work, &wake.agent] {
            std::fs::create_dir_all(folder).unwrap();
        }
        std::fs::write(wake.dir.join("instructions.md"), "x").unwrap();
        let outside = root.join("outside");
        std::fs::write(&outside, "x").unwrap();
        std::os::unix::fs::symlink(&outside, wake.work.join("link")).unwrap();
        std::os::unix::fs::symlink(&outside, wake.home.join("link")).unwrap();
        let ours = std::fs::metadata(root).unwrap().uid();
        let user = hand_over(&wake).unwrap();
        let uid = |path: &Path| std::fs::symlink_metadata(path).unwrap().uid();
        if ours != 0 {
            assert_eq!(user.0, ours);
            assert_eq!(uid(&wake.dir), ours);
            return;
        }
        assert_eq!(user, SANDBOX_USER);
        for handed in [&wake.dir, &wake.home, &wake.dir.join("instructions.md")] {
            assert_eq!(uid(handed), SANDBOX_USER.0, "{}", handed.display());
        }
        assert_eq!(uid(&wake.home.join("link")), SANDBOX_USER.0);
        assert_eq!(uid(&wake.work), SANDBOX_USER.0);
        assert_eq!(uid(&wake.work.join("link")), 0);
        assert_eq!(uid(&outside), 0);
    }
}
