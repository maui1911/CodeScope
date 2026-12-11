//! The host's git calls on its clone of the bots repo. It shells out to `git`, finds no repository
//! but the clone itself, reads only the clone's own config, and commits through a scratch index, so
//! a change in the working tree never reaches a commit. See `docs/bots/README.md` §4.4.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context, Result, bail};

use crate::time::{Millis, SECOND};

const DEVICE_NULL: &str = if cfg!(windows) { "NUL" } else { "/dev/null" };

/// The address the host commits under; `find` looks only at commits made with it.
pub const COMMITTER_EMAIL: &str = "host@codescope-bots.invalid";

static SCRATCH: AtomicU64 = AtomicU64::new(0);

/// The host's clone of the bots repo.
#[derive(Debug, Clone)]
pub struct Git {
    dir: PathBuf,
}

/// Who a commit is by: its author, while the host commits it.
#[derive(Debug, Clone, Copy)]
pub struct Author<'a> {
    /// Shown as the author's name.
    pub name: &'a str,
    /// Shown as the author's mail; an address that reaches no one.
    pub email: &'a str,
}

/// One file's new content, committed on top of `parent`.
#[derive(Debug, Clone, Copy)]
pub struct Change<'a> {
    /// The commit `HEAD` must still be; the commit fails when it moved.
    pub parent: &'a str,
    /// The file, relative to the repo's root, with `/` between folders.
    pub path: &'a str,
    /// What the file holds after the commit.
    pub content: &'a str,
    /// Who the commit is by.
    pub author: Author<'a>,
    /// The whole commit message.
    pub message: &'a str,
    /// The commit's time.
    pub at: Millis,
}

impl Git {
    /// The clone at `dir`.
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Git { dir: dir.into() }
    }

    /// The clone's folder.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The commit `HEAD` is at.
    pub fn head(&self) -> Result<String> {
        self.run(
            &["rev-parse", "--verify", "--quiet", "HEAD^{commit}"],
            None,
            &[],
        )
        .context("the bots repo has no commit to build on")
    }

    /// The file at `path` in `commit`, or `None` when that commit has none.
    pub fn read(&self, commit: &str, path: &str) -> Result<Option<String>> {
        let listed = self.run(&["ls-tree", "-z", commit, "--", path], None, &[])?;
        let Some(object) = listed.split('\0').find_map(|entry| {
            let (meta, _) = entry.split_once('\t')?;
            let mut fields = meta.split(' ');
            (fields.nth(1)? == "blob").then(|| fields.next().map(str::to_string))?
        }) else {
            return Ok(None);
        };
        let content = self.output(&["cat-file", "blob", &object], None, &[])?;
        String::from_utf8(content)
            .with_context(|| format!("{path} is not UTF-8"))
            .map(Some)
    }

    /// Writes the files of `folder` at `commit` under `dest`, a folder that is not there yet, and
    /// returns how many. Links and submodules stay out: a link could point anywhere on the host.
    pub fn export(&self, commit: &str, folder: &str, dest: &Path) -> Result<usize> {
        let listed = self.output(
            &["ls-tree", "-r", "-z", "--full-name", commit, "--", folder],
            None,
            &[],
        )?;
        std::fs::create_dir(dest).with_context(|| format!("creating {}", dest.display()))?;
        let mut written = 0;
        for entry in listed.split(|b| *b == 0).filter(|e| !e.is_empty()) {
            let entry = std::str::from_utf8(entry).context("git listed a name other than UTF-8")?;
            let (meta, path) = entry.split_once('\t').context("git listed a line without a tab")?;
            let mut fields = meta.split(' ');
            let (Some(mode), Some(kind), Some(object)) =
                (fields.next(), fields.next(), fields.next())
            else {
                bail!("git listed {meta:?}");
            };
            if kind != "blob" || mode == "120000" {
                continue;
            }
            let Some(inside) = path.strip_prefix(folder).and_then(|p| p.strip_prefix('/')) else {
                bail!("git listed {path:?} outside {folder}");
            };
            let mut file = dest.to_path_buf();
            for part in inside.split('/') {
                if matches!(part, "" | "." | "..") {
                    bail!("{path:?} is not a name the host writes");
                }
                file.push(part);
            }
            if let Some(parent) = file.parent() {
                std::fs::create_dir_all(parent)
                    .with_context(|| format!("creating {}", parent.display()))?;
            }
            let content = self.output(&["cat-file", "blob", object], None, &[])?;
            std::fs::write(&file, content).with_context(|| format!("writing {}", file.display()))?;
            written += 1;
        }
        Ok(written)
    }

    /// Commits `change` and moves `HEAD` to it, unless `HEAD` left `change.parent`. The working
    /// tree's copy of the file follows, unless it holds a change of its own. Returns the commit.
    pub fn commit(&self, change: &Change) -> Result<String> {
        let blob = self.run(
            &["hash-object", "-w", "--stdin"],
            Some(change.content.as_bytes()),
            &[],
        )?;
        let index = self.scratch_index()?;
        let committed = self.commit_through(&index, &blob, change);
        let _ = std::fs::remove_file(&index);
        let commit = committed?;
        let on_disk = std::fs::read_to_string(self.dir.join(change.path)).ok();
        if on_disk != self.read(change.parent, change.path)? {
            eprintln!(
                "codescope-bots: committed {} and left the working tree's copy, which holds a \
                 change of its own",
                change.path
            );
        } else if let Err(error) = self.run(&["checkout", &commit, "--", change.path], None, &[]) {
            eprintln!(
                "codescope-bots: committed {} but could not update the working tree: {error:#}",
                change.path
            );
        }
        Ok(commit)
    }

    fn commit_through(&self, index: &Path, blob: &str, change: &Change) -> Result<String> {
        let index = index.to_string_lossy();
        let with_index = [("GIT_INDEX_FILE", index.as_ref())];
        self.run(&["read-tree", change.parent], None, &with_index)?;
        let entry = format!("100644,{blob},{}", change.path);
        self.run(
            &["update-index", "--add", "--cacheinfo", &entry],
            None,
            &with_index,
        )?;
        let tree = self.run(&["write-tree"], None, &with_index)?;
        let date = format!("@{} +0000", change.at.div_euclid(SECOND));
        let commit = self.run(
            &[
                "commit-tree",
                "--no-gpg-sign",
                &tree,
                "-p",
                change.parent,
                "-F",
                "-",
            ],
            Some(change.message.as_bytes()),
            &[
                ("GIT_AUTHOR_NAME", change.author.name),
                ("GIT_AUTHOR_EMAIL", change.author.email),
                ("GIT_AUTHOR_DATE", &date),
                ("GIT_COMMITTER_NAME", "codescope-bots"),
                ("GIT_COMMITTER_EMAIL", COMMITTER_EMAIL),
                ("GIT_COMMITTER_DATE", &date),
            ],
        )?;
        self.run(
            &[
                "update-ref",
                "-m",
                "codescope-bots",
                "HEAD",
                &commit,
                change.parent,
            ],
            None,
            &[],
        )
        .context("the bots repo moved on while the host committed")?;
        Ok(commit)
    }

    fn scratch_index(&self) -> Result<PathBuf> {
        let git_dir = self.run(&["rev-parse", "--absolute-git-dir"], None, &[])?;
        let number = SCRATCH.fetch_add(1, Ordering::Relaxed);
        Ok(Path::new(&git_dir).join(format!(
            "codescope-bots-{}-{number}.index",
            std::process::id()
        )))
    }

    /// The newest commit the host made up to `HEAD` whose message holds the line `line`, if any.
    pub fn find(&self, line: &str) -> Result<Option<String>> {
        let pattern = format!("--grep=^{}$", escape_pattern(line));
        let committer = format!("--committer=<{}>", escape_pattern(COMMITTER_EMAIL));
        let found = self.run(
            &[
                "log",
                "-n",
                "1",
                "--format=%H",
                "--basic-regexp",
                &committer,
                &pattern,
                "HEAD",
            ],
            None,
            &[],
        )?;
        Ok((!found.is_empty()).then_some(found))
    }

    /// Runs `git` in the clone with `args`, `input` on stdin and `env` set, and returns its output
    /// as text without the last line break.
    pub(crate) fn run(
        &self,
        args: &[&str],
        input: Option<&[u8]>,
        env: &[(&str, &str)],
    ) -> Result<String> {
        let mut text = String::from_utf8(self.output(args, input, env)?)
            .context("git wrote other than UTF-8")?;
        if text.ends_with('\n') {
            text.pop();
        }
        Ok(text)
    }

    fn output(&self, args: &[&str], input: Option<&[u8]>, env: &[(&str, &str)]) -> Result<Vec<u8>> {
        let mut command = Command::new("git");
        command.arg("-C").arg(&self.dir).args(args);
        for (name, _) in std::env::vars_os() {
            if name.to_string_lossy().starts_with("GIT_") {
                command.env_remove(name);
            }
        }
        if let Some(above) = std::path::absolute(&self.dir)?.parent() {
            command.env("GIT_CEILING_DIRECTORIES", above);
        }
        command
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", DEVICE_NULL)
            .env("GIT_TERMINAL_PROMPT", "0")
            .envs(env.iter().copied())
            .stdin(if input.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = command.spawn().context("starting git")?;
        if let Some(input) = input {
            use std::io::Write;
            let mut stdin = child.stdin.take().context("git's stdin")?;
            stdin.write_all(input).context("writing to git")?;
        }
        let output = child.wait_with_output().context("waiting for git")?;
        if !output.status.success() {
            bail!(
                "git {}: {}",
                args.first().copied().unwrap_or_default(),
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
        Ok(output.stdout)
    }
}

fn escape_pattern(line: &str) -> String {
    line.chars()
        .flat_map(|c| {
            let special = "\\.[]*^$".contains(c);
            special.then_some('\\').into_iter().chain([c])
        })
        .collect()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A clone with one commit by the owner holding `files`.
    pub(crate) fn clone_with(files: &[(&str, &str)]) -> (tempfile::TempDir, Git) {
        let dir = tempfile::tempdir().unwrap();
        for (path, content) in files {
            let file = dir.path().join(path);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, content).unwrap();
        }
        let git = commit_all(dir.path());
        (dir, git)
    }

    /// Makes `dir` a clone whose one commit, by the owner, holds what `dir` holds.
    pub(crate) fn commit_all(dir: &Path) -> Git {
        let git = Git::new(dir);
        git.run(&["init", "-q", "-b", "main"], None, &[]).unwrap();
        git.run(&["add", "-A"], None, &[]).unwrap();
        let owner = [
            ("GIT_AUTHOR_NAME", "owner"),
            ("GIT_AUTHOR_EMAIL", "owner@example.invalid"),
            ("GIT_COMMITTER_NAME", "owner"),
            ("GIT_COMMITTER_EMAIL", "owner@example.invalid"),
        ];
        git.run(&["commit", "-q", "-m", "bots"], None, &owner)
            .unwrap();
        git
    }

    fn change<'a>(parent: &'a str, content: &'a str, message: &'a str) -> Change<'a> {
        Change {
            parent,
            path: "bots/sentinel/MEMORY.md",
            content,
            author: Author {
                name: "Sentinel",
                email: "sentinel@codescope-bots.invalid",
            },
            message,
            at: 1_800_000_000_000,
        }
    }

    #[test]
    fn a_commit_changes_one_file_and_leaves_the_working_tree_change_out() {
        let (dir, git) = clone_with(&[("bots/sentinel/bot.json", "{}\n")]);
        std::fs::write(
            dir.path().join("bots/sentinel/bot.json"),
            "{ \"edited\": 1 }\n",
        )
        .unwrap();
        let parent = git.head().unwrap();
        let commit = git
            .commit(&change(
                &parent,
                "- a fact\n",
                "memory\n\nHost-Call: w_1 toolu_1\n",
            ))
            .unwrap();
        assert_eq!(git.head().unwrap(), commit);
        assert_eq!(
            git.read(&commit, "bots/sentinel/MEMORY.md")
                .unwrap()
                .as_deref(),
            Some("- a fact\n")
        );
        assert_eq!(
            git.read(&commit, "bots/sentinel/bot.json")
                .unwrap()
                .as_deref(),
            Some("{}\n")
        );
        assert_eq!(git.read(&parent, "bots/sentinel/MEMORY.md").unwrap(), None);
        let on_disk = std::fs::read_to_string(dir.path().join("bots/sentinel/MEMORY.md")).unwrap();
        assert_eq!(on_disk, "- a fact\n");
        let author = git
            .run(&["log", "-1", "--format=%an <%ae> %at"], None, &[])
            .unwrap();
        assert_eq!(
            author,
            "Sentinel <sentinel@codescope-bots.invalid> 1800000000"
        );
        let index = git
            .run(&["rev-parse", "--absolute-git-dir"], None, &[])
            .unwrap();
        let left: Vec<_> = std::fs::read_dir(index)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("codescope-bots-")
            })
            .collect();
        assert!(left.is_empty(), "the scratch index is removed");
    }

    #[test]
    fn export_writes_one_folder_as_committed() {
        let (dir, git) = clone_with(&[
            ("bots/sentinel/SOUL.md", "# Sentinel\n"),
            ("bots/sentinel/skills/disk.md", "df -h\n"),
            ("bots/desk/SOUL.md", "# Desk\n"),
        ]);
        std::fs::write(dir.path().join("bots/sentinel/SOUL.md"), "changed\n").unwrap();
        let out = tempfile::tempdir().unwrap();
        let dest = out.path().join("bot");
        let head = git.head().unwrap();
        assert_eq!(git.export(&head, "bots/sentinel", &dest).unwrap(), 2);
        let soul = std::fs::read_to_string(dest.join("SOUL.md")).unwrap();
        assert_eq!(soul, "# Sentinel\n");
        assert!(dest.join("skills/disk.md").is_file());
        assert!(!out.path().join("bot/desk").exists());
        assert!(git.export(&head, "bots/sentinel", &dest).is_err());
    }

    #[test]
    fn a_change_of_the_owners_in_the_working_tree_stays() {
        let memory = "bots/sentinel/MEMORY.md";
        let (dir, git) = clone_with(&[(memory, "- a\n")]);
        let edited = "- a\n- the owner's edit, not yet committed\n";
        std::fs::write(dir.path().join(memory), edited).unwrap();
        let parent = git.head().unwrap();
        let commit = git.commit(&change(&parent, "- a\n- b\n", "b")).unwrap();
        assert_eq!(
            git.read(&commit, memory).unwrap().as_deref(),
            Some("- a\n- b\n")
        );
        let on_disk = std::fs::read_to_string(dir.path().join(memory)).unwrap();
        assert_eq!(on_disk, edited);
    }

    #[test]
    fn a_folder_that_is_no_clone_reaches_no_repository_around_it() {
        let (outer, _git) = clone_with(&[("bots/sentinel/MEMORY.md", "- a\n")]);
        let inner = outer.path().join("exported");
        std::fs::create_dir_all(&inner).unwrap();
        let error = Git::new(&inner).head().unwrap_err();
        assert!(format!("{error:#}").contains("no commit"), "{error:#}");
    }

    #[test]
    fn a_commit_on_a_parent_head_has_left_fails_and_moves_nothing() {
        let (_dir, git) = clone_with(&[("host.json", "{}\n")]);
        let parent = git.head().unwrap();
        let first = git.commit(&change(&parent, "- one\n", "one")).unwrap();
        let error = git.commit(&change(&parent, "- two\n", "two")).unwrap_err();
        assert!(format!("{error:#}").contains("moved on"), "{error:#}");
        assert_eq!(git.head().unwrap(), first);
    }

    #[test]
    fn find_matches_a_whole_line_of_a_message_the_host_committed() {
        let (_dir, git) = clone_with(&[("host.json", "{}\n")]);
        let parent = git.head().unwrap();
        let commit = git
            .commit(&change(
                &parent,
                "- x\n",
                "memory\n\nHost-Call: w_1 toolu_1.*\n",
            ))
            .unwrap();
        assert_eq!(git.find("Host-Call: w_1 toolu_1.*").unwrap(), Some(commit));
        assert_eq!(git.find("Host-Call: w_1 toolu_1").unwrap(), None);
        assert_eq!(git.find("Host-Call: w_1 toolu_1xx").unwrap(), None);
        let owner = [
            ("GIT_AUTHOR_NAME", "owner"),
            ("GIT_AUTHOR_EMAIL", "owner@example.invalid"),
            ("GIT_COMMITTER_NAME", "owner"),
            ("GIT_COMMITTER_EMAIL", "owner@example.invalid"),
        ];
        let message = "planted\n\nHost-Call: w_1 toolu_2";
        git.run(
            &["commit", "-q", "--allow-empty", "-m", message],
            None,
            &owner,
        )
        .unwrap();
        assert_eq!(git.find("Host-Call: w_1 toolu_2").unwrap(), None);
    }

    #[test]
    fn a_clone_without_a_commit_says_so() {
        let dir = tempfile::tempdir().unwrap();
        let git = Git::new(dir.path());
        git.run(&["init", "-q"], None, &[]).unwrap();
        let error = git.head().unwrap_err();
        assert!(format!("{error:#}").contains("no commit"), "{error:#}");
    }
}
