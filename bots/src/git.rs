//! The host's git calls on its clone of the bots repo. It shells out to `git`, finds no repository
//! but the clone itself, reads only the clone's own config, and commits through a scratch index, so
//! a change in the working tree never reaches a commit. See `docs/bots/README.md` §4.4.

use std::collections::BTreeSet;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

use crate::time::{Millis, SECOND};

const DEVICE_NULL: &str = if cfg!(windows) { "NUL" } else { "/dev/null" };

/// The address the host commits under; `find` looks only at commits made with it.
pub const COMMITTER_EMAIL: &str = "host@codescope-bots.invalid";

static SCRATCH: AtomicU64 = AtomicU64::new(0);
static WRITING: Mutex<()> = Mutex::new(());

const MARKER: usize = 40;
const NETWORK: Duration = Duration::from_secs(60);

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

/// Files a commit writes, by path, each with its content; `None` takes the file away.
pub type Files = Vec<(String, Option<String>)>;

/// What a git command wrote, up to a limit.
pub(crate) struct Taken {
    /// How it ended; not told when it was stopped for writing more.
    pub code: Option<i32>,
    pub bytes: Vec<u8>,
    /// Whether it wrote more.
    pub more: bool,
}

/// A commit's who, when and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitInfo {
    /// The author's name.
    pub author_name: String,
    /// The author's mail.
    pub author_email: String,
    /// When the author made it.
    pub at: Millis,
    /// The committer's mail: [`COMMITTER_EMAIL`] on the host's own commits.
    pub committer_email: String,
    /// How many parents it has: two or more for a merge.
    pub parents: usize,
    /// The whole message.
    pub message: String,
}

/// How a three-way merge of one file came out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Merged {
    /// The merged text; where both sides added lines at one place, it holds ours, then theirs.
    Clean(String),
    /// Both sides changed the same lines.
    Conflict,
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

    /// The id of what is at `path` in `commit`, a file or a folder with all in it; `None` when
    /// that commit has nothing there.
    pub fn object(&self, commit: &str, path: &str) -> Result<Option<String>> {
        let listed = self.run(&["ls-tree", "-z", commit, "--", path], None, &[])?;
        let entry = listed.split('\0').find_map(|entry| entry.split_once('\t'));
        Ok(entry.and_then(|(meta, _)| meta.split(' ').nth(2)).map(str::to_string))
    }

    /// The files under `folder` in `commit`, every folder down, as paths from the repo's root.
    pub fn files(&self, commit: &str, folder: &str) -> Result<Vec<String>> {
        let listed =
            self.output(&["ls-tree", "-r", "-z", "--name-only", commit, "--", folder], None, &[])?;
        Ok(names(&listed))
    }

    /// The newest `limit` commits up to `to` that change any of `paths`, newest first.
    pub fn log(&self, to: &str, paths: &[&str], limit: usize) -> Result<Vec<String>> {
        let limit = limit.to_string();
        let mut args = vec!["log", "-n", &limit, "--format=%H", to, "--"];
        args.extend(paths);
        let listed = self.run(&args, None, &[])?;
        Ok(listed.lines().map(str::to_string).collect())
    }

    /// Writes the files of `folder` at `commit`, or all of them for `""`, under `dest`, a folder
    /// that is not there yet, and returns how many. Links and submodules stay out: a link could
    /// point anywhere on the host.
    pub fn export(&self, commit: &str, folder: &str, dest: &Path) -> Result<usize> {
        let mut args = vec!["ls-tree", "-r", "-z", "--full-name", commit];
        if !folder.is_empty() {
            args.extend(["--", folder]);
        }
        let listed = self.output(&args, None, &[])?;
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
            let inside = if folder.is_empty() {
                Some(path)
            } else {
                path.strip_prefix(folder).and_then(|p| p.strip_prefix('/'))
            };
            let Some(inside) = inside else {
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
        let commit = self.commit_tree(change)?;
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
        self.follow(change.parent, &commit, change.path);
        Ok(commit)
    }

    /// Writes `change` as a commit on `change.parent` and returns it; no ref moves.
    pub fn commit_tree(&self, change: &Change) -> Result<String> {
        let files = [(change.path.to_string(), Some(change.content.to_string()))];
        self.commit_files(change.parent, &files, change.author, change.message, change.at)
    }

    /// Writes all of `files` as one commit on `parent` and returns it; no ref moves.
    pub fn commit_files(
        &self,
        parent: &str,
        files: &[(String, Option<String>)],
        author: Author,
        message: &str,
        at: Millis,
    ) -> Result<String> {
        let mut entries = Vec::new();
        for (path, content) in files {
            let blob = match content {
                Some(content) => {
                    let write = ["hash-object", "-w", "--stdin"];
                    Some(self.run(&write, Some(content.as_bytes()), &[])?)
                }
                None => None,
            };
            entries.push((path.as_str(), blob));
        }
        let index = self.scratch("index")?;
        let committed = self.commit_through(&index, parent, &entries, author, message, at);
        let _ = std::fs::remove_file(&index);
        committed
    }

    /// Whether the clone has a remote at all.
    pub fn has_remote(&self) -> Result<bool> {
        Ok(!self.run(&["remote"], None, &[])?.is_empty())
    }

    /// Moves `HEAD` from `from` to `to`, unless it left `from`, and brings along each file of the
    /// working tree that holds no change of its own.
    pub fn move_head(&self, from: &str, to: &str) -> Result<()> {
        self.run(&["update-ref", "-m", "codescope-bots", "HEAD", to, from], None, &[])
            .context("the bots repo moved on while the host moved it")?;
        for path in self.differ(from, to)? {
            self.follow(from, to, &path);
        }
        Ok(())
    }

    /// The files that differ between the commits `from` and `to`.
    pub fn differ(&self, from: &str, to: &str) -> Result<Vec<String>> {
        let listed = self.output(&["diff-tree", "-r", "-z", "--name-only", from, to], None, &[])?;
        Ok(names(&listed))
    }

    fn follow(&self, from: &str, to: &str, path: &str) {
        if self.beyond_a_link(path) {
            eprintln!(
                "codescope-bots: left {path} in the bots repo's working tree as it is: a folder \
                 above it is a link"
            );
            return;
        }
        let on_disk = std::fs::read_to_string(self.dir.join(path)).ok();
        let followed = match self.read(from, path) {
            Ok(before) if before != on_disk => {
                eprintln!(
                    "codescope-bots: left {path} in the bots repo's working tree as it is: it \
                     holds a change of its own"
                );
                return;
            }
            Ok(_) => match self.read(to, path) {
                Ok(Some(_)) => self.run(&["checkout", to, "--", path], None, &[]).map(drop),
                Ok(None) => self
                    .run(&["rm", "-q", "--cached", "--ignore-unmatch", "--", path], None, &[])
                    .and_then(|_| Ok(std::fs::remove_file(self.dir.join(path))?)),
                Err(error) => Err(error),
            },
            Err(error) => Err(error),
        };
        if let Err(error) = followed {
            eprintln!(
                "codescope-bots: could not bring {path} in the working tree along: {error:#}"
            );
        }
    }

    fn beyond_a_link(&self, path: &str) -> bool {
        let mut at = self.dir.clone();
        let folders = path.rsplit_once('/').map_or("", |(folders, _)| folders);
        folders.split('/').filter(|part| !part.is_empty()).any(|part| {
            at.push(part);
            std::fs::symlink_metadata(&at).is_ok_and(|meta| meta.file_type().is_symlink())
        })
    }

    fn commit_through(
        &self,
        index: &Path,
        parent: &str,
        entries: &[(&str, Option<String>)],
        author: Author,
        message: &str,
        at: Millis,
    ) -> Result<String> {
        let index = index.to_string_lossy();
        let with_index = [("GIT_INDEX_FILE", index.as_ref())];
        self.run(&["read-tree", parent], None, &with_index)?;
        for (path, blob) in entries {
            let entry = blob.as_ref().map(|blob| format!("100644,{blob},{path}"));
            let args = match &entry {
                Some(entry) => ["update-index", "--add", "--cacheinfo", entry],
                None => ["update-index", "--force-remove", "--", path],
            };
            self.run(&args, None, &with_index)?;
        }
        let tree = self.run(&["write-tree"], None, &with_index)?;
        let date = format!("@{} +0000", at.div_euclid(SECOND));
        self.run(
            &[
                "commit-tree",
                "--no-gpg-sign",
                &tree,
                "-p",
                parent,
                "-F",
                "-",
            ],
            Some(message.as_bytes()),
            &[
                ("GIT_AUTHOR_NAME", author.name),
                ("GIT_AUTHOR_EMAIL", author.email),
                ("GIT_AUTHOR_DATE", &date),
                ("GIT_COMMITTER_NAME", "codescope-bots"),
                ("GIT_COMMITTER_EMAIL", COMMITTER_EMAIL),
                ("GIT_COMMITTER_DATE", &date),
            ],
        )
    }

    /// A path in the clone's git folder that nothing uses yet, for a scratch file or folder of
    /// `kind`; the caller removes it.
    pub(crate) fn scratch(&self, kind: &str) -> Result<PathBuf> {
        let git_dir = self.run(&["rev-parse", "--absolute-git-dir"], None, &[])?;
        let number = SCRATCH.fetch_add(1, Ordering::Relaxed);
        Ok(Path::new(&git_dir).join(format!(
            "codescope-bots-{}-{number}.{kind}",
            std::process::id()
        )))
    }

    /// Holds off the process's other writers of the clone while it lives: the host's commits,
    /// and the sync's moves of `HEAD`.
    pub fn writing(&self) -> MutexGuard<'static, ()> {
        WRITING.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The branch `HEAD` is on; `None` when it is detached.
    pub fn branch(&self) -> Result<Option<String>> {
        self.maybe(&["symbolic-ref", "--quiet", "--short", "HEAD"], &[])
    }

    /// The value of `key` in the clone's own config; `None` when it is not set.
    pub fn config(&self, key: &str) -> Result<Option<String>> {
        self.maybe(&["config", "--get", key], &[])
    }

    /// The commit `name` names; `None` when it names none.
    pub fn resolve(&self, name: &str) -> Result<Option<String>> {
        let commit = format!("{name}^{{commit}}");
        self.maybe(&["rev-parse", "--verify", "--quiet", &commit], &[])
    }

    /// Points the ref `name` at `commit`.
    pub fn set_ref(&self, name: &str, commit: &str) -> Result<()> {
        self.run(&["update-ref", "-m", "codescope-bots", name, commit], None, &[])
            .map(drop)
    }

    /// Whether `ancestor` is `commit` or comes before it.
    pub fn is_ancestor(&self, ancestor: &str, commit: &str) -> Result<bool> {
        let answered = self.maybe(&["merge-base", "--is-ancestor", ancestor, commit], &[])?;
        Ok(answered.is_some())
    }

    /// The commits `to` holds and none of `not` does, oldest first.
    pub fn between(&self, not: &[&str], to: &str) -> Result<Vec<String>> {
        let mut args = vec!["rev-list", "--reverse", to, "--not"];
        args.extend(not);
        let listed = self.run(&args, None, &[])?;
        Ok(listed.lines().map(str::to_string).collect())
    }

    /// The files `commit` changes against any of its parents, or all it holds when it has none.
    pub fn changed(&self, commit: &str) -> Result<Vec<String>> {
        let listed = self.output(
            &["diff-tree", "--no-commit-id", "--root", "-m", "-r", "-z", "--name-only", commit],
            None,
            &[],
        )?;
        let unique: BTreeSet<String> = names(&listed).into_iter().collect();
        Ok(unique.into_iter().collect())
    }

    /// Who made `commit`, when, and why.
    pub fn info(&self, commit: &str) -> Result<CommitInfo> {
        let format = "--format=%an%x00%ae%x00%at%x00%ce%x00%P%x00%B";
        let text = self.output(&["log", "-1", format, commit], None, &[])?;
        let text = String::from_utf8_lossy(&text);
        let mut fields = text.splitn(6, '\0');
        let mut next = || fields.next().unwrap_or_default().to_string();
        let (author_name, author_email, at, committer_email, parents, message) =
            (next(), next(), next(), next(), next(), next());
        let at: Millis = at.parse().with_context(|| format!("git dated {commit} {at:?}"))?;
        Ok(CommitInfo {
            author_name,
            author_email,
            at: at * SECOND,
            committer_email,
            parents: parents.split_whitespace().count(),
            message: message.strip_suffix('\n').unwrap_or(&message).to_string(),
        })
    }

    /// What `[commit]` changes against each of its parents, or what changes from `[from, to]`, in
    /// `paths`, or in every file for none, as a patch.
    pub fn patch(&self, commits: &[&str], paths: &[&str]) -> Result<String> {
        let mut args = vec!["diff-tree", "--patch", "--no-commit-id", "--root", "-m", "-r"];
        args.extend(["--no-color", "--no-ext-diff", "--no-textconv"]);
        args.extend(commits);
        args.push("--");
        args.extend(paths);
        let patch = self.output(&args, None, &[])?;
        Ok(String::from_utf8_lossy(&patch).into_owned())
    }

    /// Fetches `branch` of `remote` and returns its commit; no ref but `FETCH_HEAD` moves. `env`
    /// reaches `ssh`; a remote that does not answer within a minute fails it.
    pub fn fetch(&self, remote: &str, branch: &str, env: &[(&str, &str)]) -> Result<String> {
        let refspec = format!("refs/heads/{branch}");
        let args = ["fetch", "--quiet", "--no-tags", "--refmap=", remote, &refspec];
        self.network(&args, env, NETWORK)?;
        self.resolve("FETCH_HEAD")?
            .with_context(|| format!("git fetched no commit of {remote}'s {branch}"))
    }

    /// Pushes `commit` to `branch` of `remote`, never by force, and records it as the remote's; a
    /// remote that does not answer within a minute fails it.
    pub fn push(
        &self,
        remote: &str,
        branch: &str,
        commit: &str,
        env: &[(&str, &str)],
    ) -> Result<()> {
        let refspec = format!("{commit}:refs/heads/{branch}");
        self.network(&["push", "--quiet", remote, &refspec], env, NETWORK)?;
        self.set_ref(&format!("refs/remotes/{remote}/{branch}"), commit)
    }

    /// Merges the change from `base` to `theirs` into `ours`, line by line.
    pub fn merge3(&self, base: &str, ours: &str, theirs: &str) -> Result<Merged> {
        let folder = self.scratch("merge")?;
        std::fs::create_dir(&folder).with_context(|| format!("creating {}", folder.display()))?;
        let merged = self.merge_in(&folder, base, ours, theirs);
        let _ = std::fs::remove_dir_all(&folder);
        merged
    }

    fn merge_in(&self, folder: &Path, base: &str, ours: &str, theirs: &str) -> Result<Merged> {
        let mut files = Vec::new();
        for (name, text) in [("ours", ours), ("base", base), ("theirs", theirs)] {
            let file = folder.join(name);
            std::fs::write(&file, text).with_context(|| format!("writing {}", file.display()))?;
            files.push(file.to_string_lossy().into_owned());
        }
        let marker = format!("--marker-size={MARKER}");
        let mut args = vec!["merge-file", "-p", "--diff3", &marker];
        args.extend(["-L", "ours", "-L", "base", "-L", "theirs"]);
        args.extend(files.iter().map(String::as_str));
        let output = self.spawn(&args, None, &[])?;
        let text = String::from_utf8(output.stdout).context("git merged to other than UTF-8")?;
        let marked = [ours, base, theirs].iter().any(|text| holds_a_marker(text));
        match output.status.code() {
            Some(0) => Ok(Merged::Clean(text)),
            Some(1..=127) if marked => Ok(Merged::Conflict),
            Some(1..=127) => Ok(keep_both_additions(&text)),
            _ => bail!(
                "git merge-file: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ),
        }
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

    fn maybe(&self, args: &[&str], env: &[(&str, &str)]) -> Result<Option<String>> {
        let output = self.spawn(args, None, env)?;
        match output.status.code() {
            Some(0) => {
                let text = String::from_utf8(output.stdout).context("git wrote other than UTF-8")?;
                Ok(Some(text.trim_end_matches('\n').to_string()))
            }
            Some(1) => Ok(None),
            _ => bail!(
                "git {}: {}",
                args.first().copied().unwrap_or_default(),
                String::from_utf8_lossy(&output.stderr).trim()
            ),
        }
    }

    fn output(&self, args: &[&str], input: Option<&[u8]>, env: &[(&str, &str)]) -> Result<Vec<u8>> {
        let output = self.spawn(args, input, env)?;
        if !output.status.success() {
            bail!(
                "git {}: {}",
                args.first().copied().unwrap_or_default(),
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
        Ok(output.stdout)
    }

    pub(crate) fn network(
        &self,
        args: &[&str],
        env: &[(&str, &str)],
        patience: Duration,
    ) -> Result<()> {
        let mut child = self.command(args, false, env)?.spawn().context("starting git")?;
        let drain = |pipe: Option<Box<dyn Read + Send>>| {
            std::thread::spawn(move || {
                let mut bytes = Vec::new();
                if let Some(mut pipe) = pipe {
                    let _ = pipe.read_to_end(&mut bytes);
                }
                bytes
            })
        };
        let _out = drain(child.stdout.take().map(|p| Box::new(p) as Box<dyn Read + Send>));
        let err = drain(child.stderr.take().map(|p| Box::new(p) as Box<dyn Read + Send>));
        let deadline = Instant::now() + patience;
        let status = loop {
            if let Some(status) = child.try_wait().context("waiting for git")? {
                break status;
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                bail!(
                    "git {}: no answer within {} s",
                    args.first().copied().unwrap_or_default(),
                    patience.as_secs()
                );
            }
            std::thread::sleep(Duration::from_millis(50));
        };
        if status.success() {
            return Ok(());
        }
        let stderr = err.join().unwrap_or_default();
        bail!(
            "git {}: {}",
            args.first().copied().unwrap_or_default(),
            String::from_utf8_lossy(&stderr).trim()
        )
    }

    /// Runs `git` with `args` and takes up to `most` bytes of what it writes; it is stopped when it
    /// writes more, or is not done by `until`, which is an error.
    pub(crate) fn take(&self, args: &[&str], most: usize, until: Instant) -> Result<Taken> {
        self.take_with(args, &[], most, until)
    }

    /// [`Git::take`] with `env` set.
    pub(crate) fn take_with(
        &self,
        args: &[&str],
        env: &[(&str, &str)],
        most: usize,
        until: Instant,
    ) -> Result<Taken> {
        let mut command = self.command(args, false, env)?;
        let mut child = command.stderr(Stdio::null()).spawn().context("starting git")?;
        let out = child.stdout.take().context("git's stdout")?;
        let (sender, done) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            let read = out.take(most as u64 + 1).read_to_end(&mut bytes);
            let _ = sender.send(read.map(|_| bytes));
        });
        let read = done.recv_timeout(until.saturating_duration_since(Instant::now()));
        let more = matches!(&read, Ok(Ok(bytes)) if bytes.len() > most);
        if more || !matches!(read, Ok(Ok(_))) {
            let _ = child.kill();
        }
        // It can close its output and go on.
        while child.try_wait().context("waiting for git")?.is_none() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(2));
        }
        let _ = child.kill();
        let code = child.wait().context("waiting for git")?.code();
        let what = args.iter().find(|arg| !arg.starts_with('-')).copied().unwrap_or_default();
        let mut bytes = read
            .with_context(|| format!("git {what} took too long"))?
            .with_context(|| format!("reading what git {what} writes"))?;
        bytes.truncate(most);
        Ok(Taken { code, bytes, more })
    }

    fn spawn(&self, args: &[&str], input: Option<&[u8]>, env: &[(&str, &str)]) -> Result<Output> {
        let mut child = self
            .command(args, input.is_some(), env)?
            .spawn()
            .context("starting git")?;
        if let Some(input) = input {
            let mut stdin = child.stdin.take().context("git's stdin")?;
            stdin.write_all(input).context("writing to git")?;
        }
        child.wait_with_output().context("waiting for git")
    }

    fn command(&self, args: &[&str], input: bool, env: &[(&str, &str)]) -> Result<Command> {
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
            .stdin(if input { Stdio::piped() } else { Stdio::null() })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        Ok(command)
    }
}

fn names(listed: &[u8]) -> Vec<String> {
    listed
        .split(|b| *b == 0)
        .filter(|name| !name.is_empty())
        .map(|name| String::from_utf8_lossy(name).into_owned())
        .collect()
}

fn holds_a_marker(text: &str) -> bool {
    text.lines().any(|line| {
        ['<', '|', '=', '>']
            .iter()
            .any(|mark| line.len() >= MARKER && line.bytes().take(MARKER).all(|b| b == *mark as u8))
    })
}

fn keep_both_additions(merged: &str) -> Merged {
    let mark = |c: &str, label: &str| format!("{}{label}", c.repeat(MARKER));
    let (ours_mark, base_mark) = (mark("<", " ours"), mark("|", " base"));
    let (theirs_mark, end_mark) = (mark("=", ""), mark(">", " theirs"));
    let mut kept = String::new();
    let mut lines = merged.split_inclusive('\n');
    while let Some(line) = lines.next() {
        if line.trim_end_matches(['\n', '\r']) != ours_mark {
            kept.push_str(line);
            continue;
        }
        let (mut sides, mut side) = ([String::new(), String::new(), String::new()], 0);
        loop {
            let Some(line) = lines.next() else {
                return Merged::Conflict;
            };
            let bare = line.trim_end_matches(['\n', '\r']);
            if bare == base_mark {
                side = 1;
            } else if bare == theirs_mark {
                side = 2;
            } else if bare == end_mark {
                break;
            } else {
                sides[side].push_str(line);
            }
        }
        let [ours, base, theirs] = sides;
        if !base.is_empty() {
            return Merged::Conflict;
        }
        kept.push_str(&ours);
        kept.push_str(&theirs);
    }
    Merged::Clean(kept)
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

    /// The owner, as git reads an author and a committer from the environment.
    pub(crate) const OWNER: [(&str, &str); 4] = [
        ("GIT_AUTHOR_NAME", "owner"),
        ("GIT_AUTHOR_EMAIL", "owner@example.invalid"),
        ("GIT_COMMITTER_NAME", "owner"),
        ("GIT_COMMITTER_EMAIL", "owner@example.invalid"),
    ];

    #[test]
    fn files_and_log_list_what_a_folder_holds_and_who_changed_it() {
        let (_dir, git) = clone_with(&[
            ("bots/sentinel/MEMORY.md", "- a\n"),
            ("bots/sentinel/memory/api.md", "- b\n"),
            ("bots/other/MEMORY.md", "- c\n"),
        ]);
        let first = git.head().unwrap();
        let mut listed = git.files(&first, "bots/sentinel/memory").unwrap();
        listed.sort();
        assert_eq!(listed, ["bots/sentinel/memory/api.md"]);
        assert!(git.files(&first, "bots/none").unwrap().is_empty());
        let second = git.commit(&change(&first, "- a\n- d\n", "two")).unwrap();
        let paths = ["bots/sentinel/MEMORY.md", "bots/sentinel/memory"];
        assert_eq!(git.log(&second, &paths, 10).unwrap(), [second.clone(), first.clone()]);
        assert_eq!(git.log(&second, &paths, 1).unwrap(), [second]);
        assert_eq!(git.log(&first, &["bots/none"], 10).unwrap(), Vec::<String>::new());
    }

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
    fn lines_both_sides_added_at_one_place_are_kept_ours_first() {
        let (_dir, git) = clone_with(&[("host.json", "{}\n")]);
        let merged = git
            .merge3("- a\n", "- a\n- the owner's\n", "- a\n- the host's\n")
            .unwrap();
        assert_eq!(merged, Merged::Clean("- a\n- the owner's\n- the host's\n".into()));
        let into_nothing = git.merge3("", "- the owner's\n", "- the host's\n").unwrap();
        assert_eq!(
            into_nothing,
            Merged::Clean("- the owner's\n- the host's\n".into())
        );
    }

    #[test]
    fn a_line_both_sides_changed_is_a_conflict() {
        let (_dir, git) = clone_with(&[("host.json", "{}\n")]);
        let merged = git
            .merge3("- a\n- b\n", "- a\n- b, said the owner\n", "- a\n- b, said the host\n")
            .unwrap();
        assert_eq!(merged, Merged::Conflict);
        let emptied = git.merge3("- a\n", "", "- a\n- b\n").unwrap();
        assert_eq!(emptied, Merged::Conflict);
    }

    #[test]
    fn a_conflict_around_a_line_that_looks_like_a_marker_is_left_to_the_owner() {
        let (_dir, git) = clone_with(&[("host.json", "{}\n")]);
        let marker = format!("{} ours\n", "<".repeat(MARKER));
        let ours = format!("- a\n{marker}");
        let merged = git.merge3("- a\n", &ours, "- a\n- the host's\n").unwrap();
        assert_eq!(merged, Merged::Conflict);
    }

    #[test]
    fn changes_apart_merge_and_a_marker_like_line_stays_text() {
        let (_dir, git) = clone_with(&[("host.json", "{}\n")]);
        let base = "- a\n- b\n- c\n- d\n- e\n";
        let ours = "- a, said the owner\n- b\n- c\n- d\n- e\n";
        let marker = format!("{}\n", "<".repeat(MARKER));
        let theirs = format!("- a\n- b\n- c\n- d\n- e\n{marker}");
        let merged = git.merge3(base, ours, &theirs).unwrap();
        assert_eq!(
            merged,
            Merged::Clean(format!("- a, said the owner\n- b\n- c\n- d\n- e\n{marker}"))
        );
    }

    /// Commits `files` on `parent` as the owner, `None` removing one; no ref moves.
    pub(crate) fn owner_commit(git: &Git, parent: &str, files: &[(&str, Option<&str>)]) -> String {
        let owner = [
            ("GIT_AUTHOR_NAME", "owner"),
            ("GIT_AUTHOR_EMAIL", "owner@example.invalid"),
            ("GIT_COMMITTER_NAME", "owner"),
            ("GIT_COMMITTER_EMAIL", "owner@example.invalid"),
        ];
        let index = git.scratch("index").unwrap();
        let index_env = index.to_string_lossy().into_owned();
        let with_index = [owner.as_slice(), &[("GIT_INDEX_FILE", index_env.as_str())]].concat();
        git.run(&["read-tree", parent], None, &with_index).unwrap();
        for (path, content) in files {
            match content {
                Some(content) => {
                    let blob = git
                        .run(&["hash-object", "-w", "--stdin"], Some(content.as_bytes()), &[])
                        .unwrap();
                    let entry = format!("100644,{blob},{path}");
                    git.run(&["update-index", "--add", "--cacheinfo", &entry], None, &with_index)
                        .unwrap();
                }
                None => {
                    git.run(&["rm", "-q", "--cached", path], None, &with_index)
                        .unwrap();
                }
            }
        }
        let tree = git.run(&["write-tree"], None, &with_index).unwrap();
        std::fs::remove_file(index).unwrap();
        git.run(&["commit-tree", &tree, "-p", parent, "-m", "owner"], None, &owner)
            .unwrap()
    }

    #[test]
    fn moving_head_brings_along_the_files_nobody_changed_in_the_working_tree() {
        let (dir, git) = clone_with(&[
            ("host.json", "{}\n"),
            ("bots/a/SOUL.md", "a\n"),
            ("bots/b/SOUL.md", "b\n"),
            ("bots/c/SOUL.md", "c\n"),
        ]);
        let from = git.head().unwrap();
        std::fs::write(dir.path().join("bots/b/SOUL.md"), "the owner's edit\n").unwrap();
        let to = owner_commit(
            &git,
            &from,
            &[
                ("bots/a/SOUL.md", Some("a2\n")),
                ("bots/b/SOUL.md", Some("b2\n")),
                ("bots/c/SOUL.md", None),
                ("bots/d/SOUL.md", Some("d\n")),
            ],
        );
        git.move_head(&from, &to).unwrap();
        assert_eq!(git.head().unwrap(), to);
        let read = |path: &str| std::fs::read_to_string(dir.path().join(path)).ok();
        assert_eq!(read("bots/a/SOUL.md").as_deref(), Some("a2\n"));
        assert_eq!(read("bots/b/SOUL.md").as_deref(), Some("the owner's edit\n"));
        assert_eq!(read("bots/c/SOUL.md"), None);
        assert_eq!(read("bots/d/SOUL.md").as_deref(), Some("d\n"));
        assert!(git.move_head(&from, &to).is_err(), "HEAD left from");
    }

    #[test]
    fn a_commit_tells_who_made_it_and_what_it_changed() {
        let (_dir, git) = clone_with(&[("host.json", "{}\n")]);
        let parent = git.head().unwrap();
        let commit = git
            .commit(&change(&parent, "- a\n", "memory(sentinel): remember\n\n    a\n"))
            .unwrap();
        let info = git.info(&commit).unwrap();
        assert_eq!(info.author_name, "Sentinel");
        assert_eq!(info.author_email, "sentinel@codescope-bots.invalid");
        assert_eq!(info.committer_email, COMMITTER_EMAIL);
        assert_eq!(info.at, 1_800_000_000_000);
        assert_eq!(info.message, "memory(sentinel): remember\n\n    a\n");
        assert_eq!(git.changed(&commit).unwrap(), ["bots/sentinel/MEMORY.md"]);
        assert_eq!(git.changed(&parent).unwrap(), ["host.json"]);
        assert_eq!(git.between(&[&parent], &commit).unwrap(), std::slice::from_ref(&commit));
        assert!(git.is_ancestor(&parent, &commit).unwrap());
        assert!(!git.is_ancestor(&commit, &parent).unwrap());
        assert_eq!(git.resolve("HEAD").unwrap(), Some(commit.clone()));
        assert_eq!(git.resolve("refs/remotes/origin/main").unwrap(), None);
        assert_eq!(info.parents, 1);
        assert!(git.patch(&[&commit], &[]).unwrap().contains("+- a"));
        assert_eq!(git.patch(&[&commit], &["host.json"]).unwrap(), "");
        let both = git.patch(&[&parent, &commit], &[]).unwrap();
        assert!(both.contains("+- a"), "{both}");
    }

    #[test]
    fn a_merge_lists_each_file_it_holds_other_than_a_parent_does() {
        let (_dir, git) = clone_with(&[("actions.json", "{ \"old\": 1 }\n")]);
        let old = git.head().unwrap();
        let tightened = owner_commit(&git, &old, &[("actions.json", Some("{ \"new\": 1 }\n"))]);
        let aside = owner_commit(&git, &old, &[("bots/sentinel/SOUL.md", Some("# S\n"))]);
        let tree = format!("{aside}^{{tree}}");
        let args = ["commit-tree", &tree, "-p", &tightened, "-p", &aside, "-m", "merge"];
        let merge = git.run(&args, None, &OWNER).unwrap();
        assert_eq!(git.changed(&merge).unwrap(), ["actions.json", "bots/sentinel/SOUL.md"]);
        assert_eq!(git.info(&merge).unwrap().parents, 2);
        let patch = git.patch(&[&merge], &["actions.json"]).unwrap();
        assert!(patch.contains("+{ \"old\": 1 }"), "{patch}");
    }

    /// A commit on `parent` whose author and message hold `raw` bytes as they are.
    pub(crate) fn raw_commit(git: &Git, parent: &str, raw: &[u8]) -> String {
        let tree = git.run(&["rev-parse", &format!("{parent}^{{tree}}")], None, &[]).unwrap();
        let mut object = format!("tree {tree}\nparent {parent}\nauthor own").into_bytes();
        object.extend(raw);
        object.extend(b" <own@example.invalid> 1800000000 +0000\n");
        object.extend(b"committer own <own@example.invalid> 1800000000 +0000\n\npolicy ");
        object.extend(raw);
        object.push(b'\n');
        git.run(&["hash-object", "-t", "commit", "-w", "--stdin"], Some(&object), &[])
            .unwrap()
    }

    #[test]
    fn a_commit_in_bytes_other_than_utf8_is_still_read() {
        let (_dir, git) = clone_with(&[("host.json", "{}\n")]);
        let parent = git.head().unwrap();
        let commit = raw_commit(&git, &parent, b"\xff\xfe");
        let info = git.info(&commit).unwrap();
        assert_eq!(info.author_name, "own\u{fffd}\u{fffd}");
        assert_eq!(info.message, "policy \u{fffd}\u{fffd}\n");
        assert_eq!(names(b"bots/a\xff/bot.json\0"), ["bots/a\u{fffd}/bot.json"]);
    }

    #[test]
    fn a_remote_that_does_not_answer_is_given_up() {
        let (_dir, git) = clone_with(&[("host.json", "{}\n")]);
        let silent = [("GIT_SSH_COMMAND", "sleep 30; true")];
        let started = Instant::now();
        let error = git
            .network(
                &["fetch", "--quiet", "ssh://silent.invalid/bots.git", "main"],
                &silent,
                Duration::from_secs(1),
            )
            .unwrap_err();
        assert!(format!("{error:#}").contains("no answer within 1 s"), "{error:#}");
        assert!(started.elapsed() < Duration::from_secs(10), "{:?}", started.elapsed());
    }

    #[cfg(unix)]
    #[test]
    fn a_file_beyond_a_link_in_the_working_tree_is_left_alone() {
        let (dir, git) = clone_with(&[("bots/x/victim", "K\n"), ("host.json", "{}\n")]);
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("victim"), "K\n").unwrap();
        std::fs::remove_dir_all(dir.path().join("bots/x")).unwrap();
        std::os::unix::fs::symlink(outside.path(), dir.path().join("bots/x")).unwrap();
        let from = git.head().unwrap();
        let to = owner_commit(&git, &from, &[("bots/x/victim", None)]);
        git.move_head(&from, &to).unwrap();
        assert!(outside.path().join("victim").is_file(), "the file outside the clone stays");
    }

    #[test]
    fn a_push_lands_on_the_remote_and_a_fetch_brings_its_commits() {
        let (_dir, git) = clone_with(&[("host.json", "{}\n")]);
        let remote = tempfile::tempdir().unwrap();
        let bare = Git::new(remote.path());
        bare.run(&["init", "-q", "--bare", "-b", "main"], None, &[]).unwrap();
        let url = remote.path().to_string_lossy().into_owned();
        git.run(&["remote", "add", "origin", &url], None, &[]).unwrap();
        assert_eq!(git.config("remote.origin.url").unwrap(), Some(url.clone()));
        assert_eq!(git.config("remote.upstream.url").unwrap(), None);
        assert_eq!(git.branch().unwrap().as_deref(), Some("main"));
        let head = git.head().unwrap();
        git.push("origin", "main", &head, &[]).unwrap();
        assert_eq!(bare.resolve("main").unwrap(), Some(head.clone()));
        assert_eq!(git.resolve("refs/remotes/origin/main").unwrap(), Some(head.clone()));
        let commit = git.commit(&change(&head, "- a\n", "a")).unwrap();
        git.push("origin", "main", &commit, &[]).unwrap();
        let other = tempfile::tempdir().unwrap();
        let fresh = Git::new(other.path());
        fresh.run(&["init", "-q", "-b", "main"], None, &[]).unwrap();
        fresh.run(&["remote", "add", "origin", &url], None, &[]).unwrap();
        assert_eq!(fresh.fetch("origin", "main", &[]).unwrap(), commit);
        assert_eq!(fresh.resolve("refs/remotes/origin/main").unwrap(), None);
        let error = git.push("origin", "main", &head, &[]).unwrap_err();
        assert!(format!("{error:#}").contains("git push"), "{error:#}");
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
