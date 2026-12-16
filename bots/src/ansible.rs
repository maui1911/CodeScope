//! The `ansible` runner: `ansible-playbook` from one of `host.json`'s `repos`, at a commit the
//! host pinned. A proposal's check run pins the commit and runs the playbook in check mode, its
//! diff on the proposal; the run after the approval runs only at that commit, and only when the
//! check run again just before shows the same. A playbook with a task that sets `check_mode` to
//! anything but true never runs in check mode: Ansible would run that task for real. See
//! `docs/bots/README.md` §5.4.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use serde_json::{Value, json};

use crate::git::Git;
use crate::runs::{Ran, Runner, Started, failed, run_child};

/// How long a playbook may take before the host stops it.
pub const TIMEOUT: Duration = Duration::from_secs(30 * 60);

/// The host's `ansible` runner.
#[derive(Clone)]
pub struct Ansible {
    /// Where the clones of `host.json`'s `repos` and the trees they run from live.
    pub clones: PathBuf,
    /// The host's secret store: `repo-<name>-key` fetches a repository, `ansible-key` logs in.
    pub secrets: PathBuf,
    /// The servers' host keys, as `ssh` takes them.
    pub known_hosts: PathBuf,
    /// `ansible-playbook`, or what stands in for it.
    pub program: PathBuf,
    /// What the output loses before a case sees it, or a check's digest is taken of it.
    pub redact: Arc<dyn Fn(&str) -> String + Send + Sync>,
    /// How long a playbook may take.
    pub timeout: Duration,
}

/// The repository a run's body names.
struct Source {
    name: String,
    url: String,
    branch: String,
}

impl Runner for Ansible {
    fn run(&self, started: Started) -> Pin<Box<dyn Future<Output = Ran> + Send>> {
        let this = self.clone();
        Box::pin(async move { this.carry_out(started).await })
    }
}

impl Ansible {
    async fn carry_out(&self, started: Started) -> Ran {
        let body = &started.body;
        let repo = &body["repo"];
        let (Some(name), Some(url), Some(branch)) = (
            repo["name"].as_str(),
            repo["url"].as_str(),
            repo["branch"].as_str(),
        ) else {
            return failed("the run names no repository; nothing ran".into());
        };
        let source = Source {
            name: name.into(),
            url: url.into(),
            branch: branch.into(),
        };
        let Some(words) = body["argv"].as_array().and_then(|argv| {
            argv.iter().skip(1).map(|w| w.as_str().map(str::to_string)).collect::<Option<Vec<_>>>()
        }) else {
            return failed("the run has no argv; nothing ran".into());
        };
        let wants_check = if started.kind == "check" {
            body["check_first"] == json!(true)
        } else {
            body["check"]["digest"].is_string()
        };
        let (clones, secrets) = (self.clones.clone(), self.secrets.clone());
        let pinned = tokio::task::spawn_blocking(move || {
            pin(&clones, &secrets, &source, wants_check)
        })
        .await;
        let (head, tree) = match pinned {
            Ok(Ok(pinned)) => pinned,
            Ok(Err(error)) => return failed(format!("{error:#}; nothing ran")),
            Err(error) => return failed(format!("pinning the repository: {error}; nothing ran")),
        };
        let ran = |ran: Ran| Ran {
            pinned: Some(head.clone()),
            ..ran
        };
        if started.kind == "check" {
            if !wants_check {
                return ran(Ran {
                    exit_code: Some(0),
                    ..Ran::default()
                });
            }
            return ran(self.playbook(&tree, &words, true).await);
        }
        if let Some(approved) = body["commits"][name].as_str()
            && approved != head
        {
            return ran(Ran {
                stale: true,
                ..failed(format!(
                    "{name} moved on from {approved} to {head} since the check the owner \
                     approved; nothing ran. Propose it again to show them the check at {head}"
                ))
            });
        }
        if let Some(approved) = body["check"]["digest"].as_str() {
            let check = self.playbook(&tree, &words, true).await;
            if check.error.is_some() || check.exit_code != Some(0) {
                return ran(Ran {
                    error: Some(format!(
                        "the check just before the run failed; nothing ran. {}",
                        check.error.unwrap_or_default()
                    )),
                    ..check
                });
            }
            let output = (self.redact)(&check.output);
            if crate::proposals::digest(&output) != approved {
                return ran(Ran {
                    output,
                    stale: true,
                    ..failed(
                        "the check just before the run shows other changes than the check the \
                         owner approved; nothing ran. Propose it again to show them this one"
                            .into(),
                    )
                });
            }
        }
        ran(self.playbook(&tree, &words, false).await)
    }

    /// Runs the playbook in `tree` with `words`, in check mode when `check` says so, with no
    /// environment but its own.
    async fn playbook(&self, tree: &Path, words: &[String], check: bool) -> Ran {
        let home = tree.with_extension("home");
        if let Err(error) = std::fs::create_dir_all(home.join("tmp")) {
            return failed(format!("creating {}: {error}; nothing ran", home.display()));
        }
        let mut command = tokio::process::Command::new(&self.program);
        command.args(words).arg("--diff");
        if check {
            // One host at a time, so two checks of one commit print the same.
            command.args(["--check", "--forks", "1"]);
        }
        let key = self.secrets.join(crate::paths::ANSIBLE_KEY);
        if key.is_file() {
            command.arg("--private-key").arg(&key);
        }
        command.arg("--ssh-common-args").arg(format!(
            "-o UserKnownHostsFile={} -o StrictHostKeyChecking=yes -o BatchMode=yes",
            self.known_hosts.display()
        ));
        command
            .current_dir(tree)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", &home)
            .env("LANG", "C.UTF-8")
            .env("ANSIBLE_LOCAL_TEMP", home.join("tmp"))
            .env("ANSIBLE_NOCOLOR", "1")
            .env("ANSIBLE_FORCE_COLOR", "0")
            .env("ANSIBLE_RETRY_FILES_ENABLED", "0")
            .env("ANSIBLE_HOST_KEY_CHECKING", "True")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        match tokio::time::timeout(self.timeout, run_child(command, String::new())).await {
            Ok(ran) => ran,
            Err(_) => Ran {
                uncertain: !check,
                ..failed(format!(
                    "stopped after {} minutes; {}",
                    self.timeout.as_secs() / 60,
                    if check {
                        "a check changes nothing"
                    } else {
                        "whether it took effect is unknown"
                    }
                ))
            },
        }
    }
}

/// Fetches `source`'s branch into the host's clone of it and writes that commit's files to a
/// tree of their own, afresh each time; returns the commit and the tree. A check and the run
/// after it at one commit run in the same folder, so their diffs name the same paths. With
/// `checking`, a playbook that turns check mode off for a task is refused.
fn pin(
    clones: &Path,
    secrets: &Path,
    source: &Source,
    checking: bool,
) -> Result<(String, PathBuf)> {
    let clone = clones.join(format!("{}.git", source.name));
    if !clone.join("HEAD").is_file() {
        std::fs::create_dir_all(&clone).with_context(|| format!("creating {}", clone.display()))?;
        Git::new(&clone).run(&["init", "-q", "--bare"], None, &[])?;
    }
    let git = Git::new(&clone);
    let key = secrets.join(format!("repo-{}-key", source.name));
    let ssh = if key.is_file() {
        let path = key.to_string_lossy().replace('\'', r"'\''");
        format!("ssh -i '{path}' -o IdentitiesOnly=yes {}", crate::remote::SSH_OPTIONS)
    } else {
        format!("ssh {}", crate::remote::SSH_OPTIONS)
    };
    let head = git
        .fetch(&source.url, &source.branch, &[("GIT_SSH_COMMAND", ssh.as_str())])
        .with_context(|| format!("fetching {}'s {}", source.name, source.branch))?;
    let trees = clones.join(format!("{}.trees", source.name));
    let tree = trees.join(&head);
    // Written again for every run: a playbook may change files where it runs, and what runs
    // must be the commit's files. The folder's name stays the commit's, so a check and the run
    // after it name the same paths.
    if trees.is_dir() {
        for entry in std::fs::read_dir(&trees)? {
            let path = entry?.path();
            if path.is_dir() {
                std::fs::remove_dir_all(&path)
                    .with_context(|| format!("removing {}", path.display()))?;
            }
        }
    }
    std::fs::create_dir_all(&trees)?;
    let part = trees.join(format!("{head}.part"));
    git.export(&head, "", &part)?;
    std::fs::rename(&part, &tree)?;
    if checking && let Some(at) = turns_check_mode_off(&tree)? {
        anyhow::bail!(
            "{at} sets check_mode to other than true, and Ansible runs such a task for real even \
             in check mode, so the host runs no check of {} at {head}",
            source.name
        );
    }
    Ok((head, tree))
}

/// The first place, `path:line`, in any file of `tree` that sets `check_mode` to anything but a
/// plain true. Ansible loads an included task file whatever its name, so every file counts; a
/// value on the next line, a template or a comment that looks like a setting counts too: the
/// host would rather refuse a check than run one for real.
pub fn turns_check_mode_off(tree: &Path) -> Result<Option<String>> {
    let mut files = Vec::new();
    let mut folders = vec![tree.to_path_buf()];
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(&folder)? {
            let entry = entry?;
            let path = entry.path();
            if entry.file_type()?.is_dir() {
                folders.push(path);
            } else {
                files.push(path);
            }
        }
    }
    files.sort();
    for file in files {
        let text = String::from_utf8_lossy(&std::fs::read(&file)?).into_owned();
        for (number, line) in text.lines().enumerate() {
            if sets_check_mode_off(line) {
                let shown = file.strip_prefix(tree).unwrap_or(&file).display().to_string();
                return Ok(Some(format!("{}:{}", shown.replace('\\', "/"), number + 1)));
            }
        }
    }
    Ok(None)
}

fn sets_check_mode_off(line: &str) -> bool {
    const KEY: &str = "check_mode";
    let mut from = 0;
    while let Some(found) = line[from..].find(KEY) {
        let start = from + found;
        from = start + KEY.len();
        let before = line[..start].chars().next_back();
        if before.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_') {
            continue;
        }
        let rest = line[from..].trim_start_matches(['"', '\'']).trim_start();
        let Some(value) = rest.strip_prefix([':', '=']) else {
            continue;
        };
        let value = value.trim_start();
        let end = value
            .find(|c: char| c.is_whitespace() || matches!(c, ',' | '}' | ']' | '#'))
            .unwrap_or(value.len());
        let word = value[..end].trim_matches(['"', '\'']).to_ascii_lowercase();
        if !matches!(word.as_str(), "true" | "yes" | "on") {
            return true;
        }
    }
    false
}

/// What the host's runner of `kind` is: `ssh-exec` over SSH to `bot-actor`, `ansible` here.
pub struct Hands {
    /// `ssh-exec`.
    pub ssh: crate::runs::Ssh,
    /// `ansible`.
    pub ansible: Ansible,
    /// `mail`, the mail connector's own actions.
    pub mail: crate::drafts::MailHands,
    /// `freescout`, the FreeScout connector's own actions.
    pub freescout: crate::tickets::TicketHands,
    /// `board`, the board's own action.
    pub board: crate::board::BoardHands,
    /// `api`, the changes of a connection.
    pub api: crate::connection::call::ApiHands,
}

impl Runner for Hands {
    fn run(&self, started: Started) -> Pin<Box<dyn Future<Output = Ran> + Send>> {
        match started.runner.as_str() {
            "ansible" => self.ansible.run(started),
            "mail" => self.mail.run(started),
            "freescout" => self.freescout.run(started),
            "board" => self.board.run(started),
            "api" => self.api.run(started),
            _ => self.ssh.run(started),
        }
    }
}

/// The body of a run or a proposal of an `ansible` action gets its repository, as `host.json`
/// gives it, and whether the action checks first.
pub fn add_source(body: &mut Value, name: &str, source: &crate::config::RepoSource, check: bool) {
    body["repo"] = json!({ "name": name, "url": source.url, "branch": source.branch });
    body["check_first"] = json!(check);
}

#[cfg(test)]
mod tests;
