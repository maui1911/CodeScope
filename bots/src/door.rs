//! A wake's door: the socket the host opens for one wake and mounts into that wake's sandbox only,
//! where the hook asks about tool calls and the MCP server runs host tools. Which door a question
//! comes through says which wake asks; nothing in the question can claim another. See
//! `docs/bots/agent-backends.md` §2.3 and §2.4.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use anyhow::Context;
use serde_json::{Value, json};

use crate::api::AppState;
use crate::connection::{mailbox, page, working};
use crate::db::Db;
use crate::evidence;
use crate::files::Files;
use crate::policy::{Decision, HOST_TOOLS, Policy};
use crate::reads::clip;
use crate::store::{self, case_ref, wake_ref};
use crate::time::Millis;
use crate::tools::{self, Caller};
use crate::wire::{Question, ToolResult, Verdict};

/// How long the door may take to answer once it has the question; a later answer is a refusal,
/// so the hook, which waits eight seconds from its start, never misses an `allow` it was sent.
pub const ANSWER_WITHIN: Duration = Duration::from_secs(6);

/// How long the door waits for a question to arrive whole.
pub const QUESTION_WITHIN: Duration = Duration::from_secs(10);

const SUMMARY: usize = 300;
const LOGGED_REASON: usize = 1_000;
const LOGGED_NAME: usize = 100;
const VERDICT_REASON: usize = 8_000;
const PASSES_KEPT: usize = 16;
const PASS_LASTS: Millis = 60_000;

/// The names of the secrets in the store at `dir`.
fn secret_names(dir: &std::path::Path) -> std::collections::BTreeSet<String> {
    let entries = std::fs::read_dir(dir).into_iter().flatten().flatten();
    entries.map(|entry| entry.file_name().to_string_lossy().into_owned()).collect()
}

/// The mailbox `arguments` ask for on `case`, with its servers; `Err` says why there is none.
async fn servers_of(
    state: &AppState,
    case: i64,
    arguments: &Value,
) -> mailbox::Found {
    let asked = mailbox::Asked::read(arguments)?;
    let named = asked.named()?;
    let wanted = asked.clone();
    // Looking for them says the domain out loud, so first whether it is the owner's to look for.
    let may = state.db.read(move |conn| {
        let case = crate::cases::get(conn, case)?.context("the case is gone")?;
        mailbox::may(conn, &case, &wanted)
    });
    may.await.map_err(|_| "The host could not look at this chat".to_string())??;
    let servers = match named {
        Some(named) => named,
        None => asked.servers().await?,
    };
    Ok((asked, servers))
}

/// The wake behind a door.
#[derive(Debug)]
pub struct Wake {
    /// Row id; `w_<id>` outside.
    pub wake: i64,
    /// The case it works on.
    pub case: i64,
    /// The bot it wakes.
    pub bot: String,
    /// What the bot may do in it.
    pub policy: Policy,
    /// Told when the bot's `ask` opened an ask, which ends the wake.
    pub asked: tokio::sync::Notify,
    /// The files the host gets it.
    pub files: Arc<Files>,
    passed: Mutex<Passes>,
}

#[derive(Debug, Default)]
struct Passes {
    next: u64,
    kept: VecDeque<Passed>,
}

#[derive(Debug)]
struct Passed {
    #[cfg_attr(not(unix), expect(dead_code))]
    number: u64,
    tool: String,
    input: Value,
    call: Option<String>,
    at: Millis,
}

impl Wake {
    /// A wake whose door has let no host tool through yet.
    pub fn new(wake: i64, case: i64, bot: impl Into<String>, policy: Policy) -> Self {
        Wake {
            wake,
            case,
            bot: bot.into(),
            policy,
            asked: tokio::sync::Notify::new(),
            files: Arc::default(),
            passed: Mutex::new(Passes::default()),
        }
    }

    /// Has the host put the files it gets the bot in `folder`.
    pub fn with_files(mut self, folder: PathBuf) -> Self {
        self.files = Arc::new(Files::new(folder));
        self
    }

    /// Decides a hook's question and records it in the log as `wake.tool`; a call the host
    /// cannot record is refused.
    pub async fn answer(&self, db: &Db, question: Question, now: Millis) -> Verdict {
        self.judge(db, question, now).await.0
    }

    async fn judge(&self, db: &Db, question: Question, now: Millis) -> (Verdict, Option<u64>) {
        let Question::PreToolUse {
            tool_name,
            tool_input,
            tool_use_id,
        } = question
        else {
            let refused = Verdict::deny("The hook asks only whether a tool call may run.");
            return (refused, None);
        };
        let mut verdict = match self.policy.decide(&tool_name, &tool_input) {
            Decision::Allow => Verdict {
                allow: true,
                reason: String::new(),
            },
            Decision::Deny(reason) => Verdict::deny(clip(&reason, VERDICT_REASON)),
        };
        let mut entry = self.entry(tool_use_id.as_deref());
        entry["tool"] = json!(clip(&tool_name, LOGGED_NAME));
        entry["allowed"] = json!(verdict.allow);
        if let Some(what) = self.summary(&tool_name, &tool_input) {
            entry["what"] = json!(what);
        }
        if !verdict.allow {
            entry["reason"] = json!(clip(&self.policy.redact(&verdict.reason), LOGGED_REASON));
        }
        // A read the hook lets run is kept with its call, so its output can become evidence; one
        // of outside text taints the case, with a call id or without.
        let template = match verdict.allow && tool_name == "Bash" {
            true => self.policy.read_of(&tool_input),
            false => None,
        };
        let outside = template.is_some_and(|read| read.outside);
        let read = match (&tool_use_id, template) {
            (Some(call), Some(read)) => {
                let command = tool_input["command"].as_str().unwrap_or_default().to_string();
                Some((call.clone(), read.id.clone(), command))
            }
            _ => None,
        };
        if !self.record(db, "wake.tool", entry, now).await
            || !self.record_read(db, read, outside, now).await
        {
            verdict = Verdict::deny("The host could not record this call, so it is refused.");
        }
        if !verdict.allow || !tool_name.starts_with(HOST_TOOLS) {
            return (verdict, None);
        }
        let mut passes = self.passed.lock().unwrap_or_else(PoisonError::into_inner);
        if passes.kept.len() == PASSES_KEPT {
            passes.kept.pop_front();
        }
        let number = passes.next;
        passes.next += 1;
        passes.kept.push_back(Passed {
            number,
            tool: tool_name,
            input: tool_input,
            call: tool_use_id,
            at: now,
        });
        (verdict, Some(number))
    }

    /// Runs a host tool, once per call, and records it as `wake.host_tool`; a call the hook did
    /// not let through first is refused. An ask that opened, or a chat that moved to another bot,
    /// tells [`Wake::asked`].
    pub async fn call(
        &self,
        state: &AppState,
        name: String,
        arguments: Value,
        now: Millis,
    ) -> ToolResult {
        let pass = self.take_pass(&format!("{HOST_TOOLS}{name}"), &arguments, now);
        let (wake, case, bot) = (self.wake, self.case, self.bot.clone());
        let outside = tools::CHANGE_OUTSIDE.contains(&name.as_str());
        // After each of these the wake has nothing left to do on its case.
        let asking = [
            "ask",
            crate::character::TOOL,
            crate::chief::PROPOSE,
            crate::chief::HAND_OVER,
        ]
        .contains(&name.as_str());
        let secrets = state.secrets_dir().map(|dir| secret_names(&dir)).unwrap_or_default();
        // It takes this wake's secrets out of what it reads.
        let rules = (name == "history").then(|| self.policy.clone());
        let commits = matches!(name.as_str(), "remember" | "forget");
        let repo = state.repo();
        // Read before the transaction, which waits for no network.
        let (mut issues, mut found, mut looked, mut mail) = (None, None, None, None);
        if pass.is_some() && self.policy.is_working_out() {
            return self.work_out(state, name, arguments, pass, now).await;
        }
        match (&pass, name.as_str()) {
            (Some(_), "issues") => {
                let read = crate::board::issues::read(state, &bot, &self.policy, &arguments).await;
                issues = Some(read);
            }
            (Some(_), crate::connection::call::TOOL) => {
                let on = (bot.as_str(), case);
                let read = crate::connection::call::read(state, on, &self.policy, &arguments);
                looked = Some((read.await, self.files.clone()));
            }
            (Some(_), crate::code::TOOL) => {
                let read = crate::code::read(state, &bot, &self.policy, &arguments);
                looked = Some((read.await, self.files.clone()));
            }
            (Some(_), "follow_issue") => {
                found = Some(crate::board::issues::find(state, &bot, &arguments).await);
            }
            (Some(_), mailbox::TOOL) => mail = Some(servers_of(state, case, &arguments).await),
            _ => {}
        }
        let ran = state
            .db
            .write(move |tx| {
                let caller = Caller {
                    wake,
                    case,
                    bot: &bot,
                };
                let Some(call) = pass else {
                    let refused = ToolResult::refused(
                        "This call did not pass the hook, so the host refuses it. Nothing was \
                         changed.",
                    );
                    tools::record(tx, caller, &name, &arguments, None, &refused, now)?;
                    return Ok(refused);
                };
                if let Some(read) = issues {
                    return tools::issues(tx, caller, &arguments, call.as_deref(), read, now);
                }
                if let Some((read, files)) = looked {
                    let call = call.as_deref();
                    return tools::look_up(tx, caller, (&name, &arguments), call, read, &files, now);
                }
                if let Some(rules) = rules {
                    return tools::history(tx, caller, &arguments, call.as_deref(), &rules, now);
                }
                if let Some(found) = found {
                    let call = call.as_deref();
                    return tools::follow_issue(tx, caller, &arguments, call, found, now);
                }
                if let Some(mail) = mail {
                    let call = call.as_deref();
                    let found = (mail, &secrets);
                    return tools::connect_mailbox(tx, &repo, caller, &arguments, call, found, now);
                }
                tools::run(tx, &repo, caller, &name, &arguments, call.as_deref(), now)
            })
            .await;
        let result = ran.unwrap_or_else(|error| {
            eprintln!(
                "codescope-bots: a host tool of {}: {error:#}",
                wake_ref(self.wake)
            );
            ToolResult::refused(if outside {
                "The host could not finish this call, and it may or may not have taken effect. \
                 A repeat is safe: memory that changed already stays as it is."
            } else {
                "The host could not carry out this call, so nothing was changed. Try again."
            })
        });
        if asking && !result.is_error {
            self.asked.notify_one();
        }
        if commits && !result.is_error {
            state.sync_now();
        }
        result
    }

    /// [`Wake::call`] for a wake that works a connection out.
    async fn work_out(
        &self,
        state: &AppState,
        name: String,
        arguments: Value,
        pass: Option<Option<String>>,
        now: Millis,
    ) -> ToolResult {
        let (wake, case, bot) = (self.wake, self.case, self.bot.clone());
        let page = if name == page::TOOL {
            let it = state.db.read(move |conn| working::of_case(conn, case)).await;
            let address = it.ok().flatten().and_then(|it| it.address);
            let read = page::read(&arguments, address.as_deref()).await;
            // A page could hold what is a secret of the host's, as any text may.
            Some(read.map(|read| page::Page { text: self.policy.redact(&read.text), ..read }))
        } else {
            None
        };
        let secrets = state.secrets_dir().map(|dir| secret_names(&dir)).unwrap_or_default();
        let (repo, call) = (state.repo(), pass.flatten());
        let ran = state.db.write(move |tx| {
            let caller = Caller { wake, case, bot: &bot };
            let (call, name) = (call.as_deref(), name.as_str());
            tools::working_out(tx, &repo, caller, name, &arguments, call, page, &secrets, now)
        });
        ran.await.unwrap_or_else(|error| {
            eprintln!("codescope-bots: a tool of {}: {error:#}", wake_ref(self.wake));
            ToolResult::refused(
                "The host could not carry out this call, so nothing was changed. Try again.",
            )
        })
    }

    fn take_pass(&self, tool: &str, input: &Value, now: Millis) -> Option<Option<String>> {
        let mut passes = self.passed.lock().unwrap_or_else(PoisonError::into_inner);
        passes.kept.retain(|pass| now - pass.at <= PASS_LASTS);
        let at = passes
            .kept
            .iter()
            .rposition(|pass| pass.tool == tool && pass.input == *input)?;
        passes.kept.remove(at).map(|pass| pass.call)
    }

    #[cfg(unix)]
    fn drop_pass(&self, number: Option<u64>) {
        let Some(number) = number else { return };
        let mut passes = self.passed.lock().unwrap_or_else(PoisonError::into_inner);
        passes.kept.retain(|pass| pass.number != number);
    }

    /// Refuses a question the door could not read, and records the refusal.
    pub async fn refuse_unread(&self, db: &Db, why: &str, now: Millis) -> Verdict {
        let reason = format!("The host could not read this call ({why}), so it is refused.");
        let mut entry = self.entry(None);
        entry["allowed"] = json!(false);
        entry["reason"] = json!(reason);
        self.record(db, "wake.tool", entry, now).await;
        Verdict::deny(reason)
    }

    /// Records that the answer to `call` did not reach the hook in time, so the call did not run,
    /// and forgets it as a read: what comes back for it is a refusal, not evidence.
    pub async fn record_undelivered(&self, db: &Db, call: Option<&str>, why: &str, now: Millis) {
        let mut entry = self.entry(call);
        entry["allowed"] = json!(false);
        entry["undelivered"] = json!(true);
        entry["reason"] = json!(why);
        self.record(db, "wake.tool", entry, now).await;
        let Some(call) = call.map(str::to_string) else {
            return;
        };
        let wake = self.wake;
        if let Err(error) = db.write(move |tx| evidence::unran(tx, wake, &call)).await {
            eprintln!("codescope-bots: forgetting a read of {}: {error:#}", wake_ref(wake));
        }
    }

    fn entry(&self, call: Option<&str>) -> Value {
        json!({
            "wake": wake_ref(self.wake), "case": case_ref(self.case), "bot": self.bot,
            "call": call.map(|c| clip(c, LOGGED_NAME)),
        })
    }

    async fn record_read(
        &self,
        db: &Db,
        read: Option<(String, String, String)>,
        outside: bool,
        now: Millis,
    ) -> bool {
        if read.is_none() && !outside {
            return true;
        }
        let (wake, case) = (self.wake, self.case);
        let kept = db
            .write(move |tx| {
                // Its output reaches the bot after this: outside text taints the case first.
                if outside {
                    crate::cases::taint(tx, case, now)?;
                }
                match read {
                    Some((call, read, command)) => {
                        evidence::ran(tx, wake, case, &call, &read, &command, now)
                    }
                    None => Ok(()),
                }
            })
            .await;
        if let Err(error) = &kept {
            eprintln!("codescope-bots: recording a read of {}: {error:#}", wake_ref(self.wake));
        }
        kept.is_ok()
    }

    async fn record(&self, db: &Db, kind: &'static str, entry: Value, now: Millis) -> bool {
        match db.write(move |tx| store::log(tx, now, kind, entry)).await {
            Ok(_) => true,
            Err(error) => {
                eprintln!(
                    "codescope-bots: recording a tool call of {}: {error:#}",
                    wake_ref(self.wake)
                );
                false
            }
        }
    }

    fn summary(&self, tool: &str, input: &Value) -> Option<String> {
        if tool.starts_with(HOST_TOOLS) {
            return None;
        }
        let field = match tool {
            "Bash" => "command",
            "NotebookEdit" => "notebook_path",
            "WebSearch" => "query",
            _ => "file_path",
        };
        let text = input.get(field)?.as_str()?;
        Some(clip(&self.policy.redact(text), SUMMARY))
    }
}

/// An open door; dropping it closes the socket, ends the calls it is answering, and removes its
/// file unless another door has taken the path since.
#[cfg(unix)]
pub struct Door {
    task: tokio::task::JoinHandle<()>,
    path: std::path::PathBuf,
    file: (u64, u64),
}

#[cfg(unix)]
impl Drop for Door {
    fn drop(&mut self) {
        self.task.abort();
        if identity(&self.path).is_some_and(|file| file == self.file) {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

#[cfg(unix)]
fn identity(path: &std::path::Path) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::symlink_metadata(path).ok()?;
    Some((meta.dev(), meta.ino()))
}

/// Opens the door of `wake` at `path`, replacing a socket a crashed host left there.
#[cfg(unix)]
pub fn open(
    path: &std::path::Path,
    state: AppState,
    wake: Arc<Wake>,
) -> anyhow::Result<Door> {
    use anyhow::Context;

    match std::fs::remove_file(path) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
            return Err(error).with_context(|| format!("clearing {}", path.display()));
        }
        _ => {}
    }
    let listener = tokio::net::UnixListener::bind(path)
        .with_context(|| format!("opening {}", path.display()))?;
    let file = identity(path).with_context(|| format!("reading {}", path.display()))?;
    let task = tokio::spawn(async move {
        let mut calls = tokio::task::JoinSet::new();
        loop {
            tokio::select! {
                accepted = listener.accept() => match accepted {
                    Ok((stream, _)) => {
                        let (state, wake) = (state.clone(), wake.clone());
                        calls.spawn(async move {
                            if let Err(error) = serve_one(stream, &state, &wake).await {
                                eprintln!(
                                    "codescope-bots: the door of {}: {error:#}",
                                    wake_ref(wake.wake)
                                );
                            }
                        });
                    }
                    Err(error) => {
                        eprintln!(
                            "codescope-bots: the door of {} cannot take a call: {error}",
                            wake_ref(wake.wake)
                        );
                        tokio::time::sleep(Duration::from_millis(500)).await;
                    }
                },
                Some(_) = calls.join_next(), if !calls.is_empty() => {}
            }
        }
    });
    Ok(Door {
        task,
        path: path.to_path_buf(),
        file,
    })
}

#[cfg(unix)]
async fn serve_one(
    stream: tokio::net::UnixStream,
    state: &AppState,
    wake: &Wake,
) -> anyhow::Result<()> {
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

    let (read, mut write) = stream.into_split();
    let mut line = String::new();
    let mut reader = BufReader::new(read.take(crate::wire::MAX_QUESTION + 1));
    let arrived = tokio::time::timeout(QUESTION_WITHIN, reader.read_line(&mut line)).await;
    let started = tokio::time::Instant::now();
    let question = match arrived {
        Err(_) => Err("it did not arrive in time"),
        Ok(Err(_)) => Err("it is not text"),
        Ok(Ok(_)) if !line.ends_with('\n') => Err("it is cut off or too large"),
        Ok(Ok(_)) => {
            serde_json::from_str::<Question>(line.trim_end()).map_err(|_| "it is not a question")
        }
    };
    let (mut call, mut pass) = (None, None);
    let mut verdict = match question {
        Ok(Question::HostTool { name, arguments }) => {
            let result = wake.call(state, name, arguments, state.now()).await;
            let mut answer = serde_json::to_vec(&result)?;
            answer.push(b'\n');
            write.write_all(&answer).await?;
            write.shutdown().await?;
            return Ok(());
        }
        Ok(question @ Question::PreToolUse { .. }) => {
            if let Question::PreToolUse { tool_use_id, .. } = &question {
                call = tool_use_id.clone();
            }
            let verdict;
            (verdict, pass) = wake.judge(&state.db, question, state.now()).await;
            verdict
        }
        Err(why) => wake.refuse_unread(&state.db, why, state.now()).await,
    };
    if verdict.allow && started.elapsed() > ANSWER_WITHIN {
        let why = "the host decided too late, so the call is refused";
        wake.drop_pass(pass);
        wake.record_undelivered(&state.db, call.as_deref(), why, state.now())
            .await;
        verdict = Verdict::deny(format!("{}. Try again.", capitalized(why)));
    }
    let mut answer = serde_json::to_vec(&verdict)?;
    answer.push(b'\n');
    let sent = write.write_all(&answer).await;
    if verdict.allow && sent.is_err() {
        let why = "the hook was gone before the answer reached it";
        wake.drop_pass(pass);
        wake.record_undelivered(&state.db, call.as_deref(), why, state.now())
            .await;
    }
    sent?;
    write.shutdown().await?;
    Ok(())
}

#[cfg(unix)]
fn capitalized(text: &str) -> String {
    let mut chars = text.chars();
    chars
        .next()
        .map(|first| first.to_uppercase().chain(chars).collect())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::cases;
    use crate::config::Repo;
    use crate::config::tests::write_repo;

    const TOKEN: &str = "sk-ant-oat01-0123456789abcdef";

    async fn setup() -> (tempfile::TempDir, AppState, Arc<Wake>) {
        setup_with(None).await
    }

    /// With `reads` as the repo's `reads.json`, when given.
    async fn setup_with(reads: Option<&str>) -> (tempfile::TempDir, AppState, Arc<Wake>) {
        let dir = tempfile::tempdir().unwrap();
        let repo_dir = dir.path().join("repo");
        std::fs::create_dir_all(&repo_dir).unwrap();
        write_repo(&repo_dir);
        if let Some(reads) = reads {
            std::fs::write(repo_dir.join("reads.json"), reads).unwrap();
        }
        let repo = Repo::load(&repo_dir).unwrap();
        let db = Db::open(&dir.path().join("host.db")).unwrap();
        let (case, wake) = db
            .write(|tx| Ok(crate::tools::tests::case_and_wake(tx)))
            .await
            .unwrap();
        let policy = Policy::new(&repo.bots["sentinel"], &repo, &[TOKEN.to_string()]);
        let wake = Arc::new(Wake::new(wake, case, "sentinel", policy));
        let state = AppState::new(db, repo, Arc::new(|| 1_000));
        (dir, state, wake)
    }

    fn bash(command: &str) -> Question {
        Question::PreToolUse {
            tool_name: "Bash".into(),
            tool_input: json!({ "command": command }),
            tool_use_id: Some("toolu_1".into()),
        }
    }

    async fn logged(db: &Db) -> Vec<Value> {
        db.read(|conn| store::log_after(conn, 0, 100))
            .await
            .unwrap()
            .into_iter()
            .filter(|e| e.kind == "wake.tool")
            .map(|e| e.data)
            .collect()
    }

    #[tokio::test]
    async fn a_read_the_hook_lets_run_is_kept_for_evidence_and_a_refused_one_is_not() {
        let (_dir, state, wake) = setup().await;
        assert!(wake.answer(&state.db, bash("ssh web-1  docker ps"), 1).await.allow);
        let other = Question::PreToolUse {
            tool_name: "Bash".into(),
            tool_input: json!({ "command": "ssh web-1 reboot" }),
            tool_use_id: Some("toolu_2".into()),
        };
        assert!(!wake.answer(&state.db, other, 2).await.allow);
        let kept: Vec<(String, String, String)> = state
            .db
            .read(|conn| {
                let mut rows = conn.prepare("SELECT call_id, read, command FROM reads")?;
                let rows = rows.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
                Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
            })
            .await
            .unwrap();
        let docker_ps = ("toolu_1".into(), "docker-ps".into(), "ssh web-1 docker ps".into());
        assert_eq!(kept, [docker_ps]);
    }

    async fn tainted(state: &AppState, wake: &Wake) -> bool {
        let case = wake.case;
        let read = state.db.read(move |conn| crate::cases::get(conn, case)).await;
        read.unwrap().unwrap().tainted
    }

    #[tokio::test]
    async fn a_read_of_outside_text_taints_its_case_and_one_the_owner_vouches_for_does_not() {
        // A template says nothing: its output is outside text, as a log or a fetched page is.
        let (_dir, state, wake) = setup().await;
        assert!(!wake.answer(&state.db, bash("ssh web-1 reboot"), 1).await.allow);
        assert!(!tainted(&state, &wake).await, "a refused read brings in nothing");
        assert!(wake.answer(&state.db, bash("ssh web-1 docker ps"), 2).await.allow);
        assert!(tainted(&state, &wake).await);

        // A call that names no tool_use_id keeps no evidence, but its output still comes in.
        let (_dir, state, wake) = setup().await;
        let unnamed = Question::PreToolUse {
            tool_name: "Bash".into(),
            tool_input: json!({ "command": "ssh web-1 docker ps" }),
            tool_use_id: None,
        };
        assert!(wake.answer(&state.db, unnamed, 1).await.allow);
        assert!(tainted(&state, &wake).await, "a read without an id taints too");

        let vouched = r#"[ { "id": "docker-ps", "argv": ["ssh", "{host}", "docker", "ps"],
                             "outside": false } ]"#;
        let (_dir, state, wake) = setup_with(Some(vouched)).await;
        assert!(wake.answer(&state.db, bash("ssh web-1 docker ps"), 1).await.allow);
        assert!(!tainted(&state, &wake).await);
    }

    #[tokio::test]
    async fn every_call_is_decided_and_recorded_without_its_secrets() {
        let (_dir, state, wake) = setup().await;
        let allowed = wake.answer(&state.db, bash("ssh web-1 docker ps"), 1).await;
        assert!(allowed.allow, "{allowed:?}");
        let refused = wake
            .answer(&state.db, bash(&format!("rg -n -- {TOKEN} /work")), 2)
            .await;
        assert!(!refused.allow);
        let log = logged(&state.db).await;
        assert_eq!(log.len(), 2);
        assert_eq!(log[0]["wake"], wake_ref(wake.wake));
        assert_eq!(log[0]["case"], case_ref(wake.case));
        assert_eq!(log[0]["what"], "ssh web-1 docker ps");
        assert_eq!(log[0]["allowed"], true);
        assert_eq!(log[1]["allowed"], false);
        assert_eq!(log[1]["what"], "rg -n -- [secret] /work");
        assert!(!log[1].to_string().contains(TOKEN));
        assert!(log[1]["reason"].as_str().unwrap().contains("secret"));
    }

    fn hook_asks(tool: &str, input: Value, call: &str) -> Question {
        Question::PreToolUse {
            tool_name: tool.into(),
            tool_input: input,
            tool_use_id: Some(call.into()),
        }
    }

    async fn messages(db: &Db) -> i64 {
        db.read(|conn| {
            Ok(conn.query_row(
                "SELECT COUNT(*) FROM timeline WHERE kind = 'message'",
                [],
                |row| row.get(0),
            )?)
        })
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn a_host_tool_runs_once_and_only_after_the_hook_let_it_through() {
        let (_dir, state, wake) = setup().await;
        let text = json!({ "text": "web-1 is out of memory" });
        let early = wake.call(&state, "reply".into(), text.clone(), 1).await;
        assert!(
            early.is_error && early.text.contains("did not pass the hook"),
            "{early:?}"
        );
        let pass = hook_asks("mcp__host__reply", text.clone(), "toolu_9");
        assert!(wake.answer(&state.db, pass, 2).await.allow);
        let other = json!({ "text": "something else" });
        let swapped = wake.call(&state, "reply".into(), other, 3).await;
        assert!(swapped.is_error, "{swapped:?}");
        let done = wake.call(&state, "reply".into(), text.clone(), 4).await;
        assert!(!done.is_error, "{done:?}");
        let again = wake.call(&state, "reply".into(), text, 5).await;
        assert!(again.is_error, "one pass is one call: {again:?}");
        assert_eq!(messages(&state.db).await, 1);
        let refused = hook_asks(
            "mcp__host__reply",
            json!({ "text": format!("token {TOKEN}") }),
            "toolu_10",
        );
        assert!(!wake.answer(&state.db, refused, 6).await.allow);
        let leaked = wake
            .call(
                &state,
                "reply".into(),
                json!({ "text": format!("token {TOKEN}") }),
                7,
            )
            .await;
        assert!(leaked.is_error, "a refused call leaves no pass: {leaked:?}");
        let host_calls: Vec<Value> = state
            .db
            .read(|conn| store::log_after(conn, 0, 100))
            .await
            .unwrap()
            .into_iter()
            .filter(|e| e.kind == "wake.host_tool")
            .map(|e| e.data)
            .collect();
        let done: Vec<bool> = host_calls.iter().map(|e| e["done"] == true).collect();
        assert_eq!(done, [false, false, true, false, false]);
        assert_eq!(host_calls[2]["call"], "toolu_9");
    }

    #[tokio::test]
    async fn an_earlier_case_reaches_the_bot_without_secrets_and_taints_its_case() {
        let (_dir, state, wake) = setup().await;
        let earlier = state.db.write(|tx| {
            let id = cases::open(
                tx,
                &cases::NewCase {
                    bot: "sentinel",
                    kind: codescope_bots_proto::CaseKind::Incident,
                    title: "api down before",
                    priority: codescope_bots_proto::Priority::Normal,
                    subject: "kuma:monitor/99",
                    follows: None,
                },
                1,
            )?;
            let said = json!({ "from": "sentinel", "text": format!("the log had {TOKEN} in it") });
            cases::timeline(tx, id, "message", said, 1)?;
            cases::taint(tx, id, 1)?;
            Ok(id)
        });
        let asked = json!({ "case": crate::store::case_ref(earlier.await.unwrap()) });
        assert!(!tainted(&state, &wake).await);
        let pass = hook_asks("mcp__host__history", asked.clone(), "toolu_1");
        assert!(wake.answer(&state.db, pass, 2).await.allow);
        let read = wake.call(&state, "history".into(), asked, 3).await;
        assert!(read.text.contains("the log had [secret] in it"), "{read:?}");
        let kept = state.db.read(|conn| {
            Ok(conn.query_row("SELECT result FROM host_calls", [], |row| row.get::<_, String>(0))?)
        });
        assert_eq!(kept.await.unwrap(), read.text, "the host keeps no secret either");
        assert!(tainted(&state, &wake).await);
    }

    #[tokio::test]
    async fn moving_a_chat_ends_the_wake_and_a_refused_move_does_not() {
        use crate::talks::tests::add_bot;
        let dir = tempfile::tempdir().unwrap();
        write_repo(dir.path());
        add_bot(dir.path(), "chief", "Chief", &[], true);
        add_bot(dir.path(), "courier", "Courier", &[], true);
        std::fs::write(dir.path().join("owner.json"), r#"{ "default_bot": "chief" }"#).unwrap();
        let repo = Repo::load(dir.path()).unwrap();
        let policy = Policy::new(&repo.bots["chief"], &repo, &[]);
        let state_dir = tempfile::tempdir().unwrap();
        let db = Db::open(&state_dir.path().join("host.db")).unwrap();
        let state = AppState::new(db, repo.clone(), Arc::new(|| 1_000));
        let started = state.db.write(move |tx| {
            let event = codescope_bots_proto::Event {
                id: "m1".into(),
                connector: "codescope".into(),
                kind: "message".into(),
                subject: "codescope:chat/1".into(),
                actor: Some(json!({ "codescope": "d_1" })),
                to: Some("chief".into()),
                occurred_at: crate::time::rfc3339(1_000),
                title: String::new(),
                body: "What do we eat?".into(),
                data: json!({}),
            };
            crate::router::route(tx, &repo, &event, Some("codescope"), 1_000)?;
            Ok(crate::wakes::start_next(tx, &repo, &|_| true, 1_000)?.unwrap())
        });
        let started = started.await.unwrap();
        let wake = Wake::new(started.wake, started.case, "chief", policy);
        let ended = async || {
            let told = wake.asked.notified();
            tokio::time::timeout(std::time::Duration::from_millis(50), told).await.is_ok()
        };
        for (to, ends) in [("nobody", false), ("courier", true)] {
            let asked = json!({ "bot": to, "note": "It is about food." });
            let pass = hook_asks("mcp__host__hand_over", asked.clone(), to);
            assert!(wake.answer(&state.db, pass, 1_000).await.allow);
            let said = wake.call(&state, "hand_over".into(), asked, 1_000).await;
            assert_eq!((!said.is_error, ended().await), (ends, ends), "{said:?}");
        }
    }

    #[tokio::test]
    async fn a_call_takes_the_newest_live_pass_and_a_refused_call_has_a_row() {
        let (_dir, state, wake) = setup().await;
        let text = json!({ "text": "web-1 is back" });
        for (call, at) in [("toolu_1", 1), ("toolu_2", 2)] {
            let pass = hook_asks("mcp__host__reply", text.clone(), call);
            assert!(wake.answer(&state.db, pass, at).await.allow);
        }
        let done = wake.call(&state, "reply".into(), text.clone(), 3).await;
        assert!(!done.is_error, "{done:?}");
        let late = wake
            .call(&state, "reply".into(), text, 3 + PASS_LASTS)
            .await;
        assert!(late.is_error, "an old pass lapses: {late:?}");
        let rows = state
            .db
            .read(|conn| {
                let sql = "SELECT call_id, is_error FROM host_calls ORDER BY id";
                let mut query = conn.prepare(sql)?;
                let rows = query
                    .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                    .collect::<rusqlite::Result<Vec<(Option<String>, bool)>>>()?;
                Ok(rows)
            })
            .await
            .unwrap();
        assert_eq!(rows, [(Some("toolu_2".into()), false), (None, true)]);
    }

    #[tokio::test]
    async fn a_refusal_is_logged_short_and_without_secrets() {
        let (_dir, state, wake) = setup().await;
        let rebuilt = "ssh 'sk-ant-oat01-''0123456789abcdef' docker ps";
        let huge = format!("rg -n -- {} /etc", "a".repeat(1 << 20));
        for (at, command) in [rebuilt, huge.as_str()].into_iter().enumerate() {
            let refused = wake.answer(&state.db, bash(command), at as i64).await;
            assert!(!refused.allow);
            assert!(
                refused.reason.len() <= VERDICT_REASON + 4,
                "{}",
                refused.reason.len()
            );
        }
        let long_name = Question::PreToolUse {
            tool_name: "X".repeat(100_000),
            tool_input: json!({}),
            tool_use_id: Some("t".repeat(100_000)),
        };
        assert!(!wake.answer(&state.db, long_name, 3).await.allow);
        let unread = wake
            .refuse_unread(&state.db, "it is not a question", 4)
            .await;
        assert!(!unread.allow);
        let log = logged(&state.db).await;
        assert_eq!(log.len(), 4);
        for entry in &log {
            assert!(!entry.to_string().contains(TOKEN), "{entry}");
            assert!(
                entry.to_string().len() < 3_000,
                "{} bytes",
                entry.to_string().len()
            );
        }
        assert_eq!(log[3]["allowed"], false);
        assert!(
            log[3]["reason"]
                .as_str()
                .unwrap()
                .contains("not a question")
        );
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn the_hook_asks_through_the_door_and_a_dead_door_refuses() {
        let (dir, state, wake) = setup().await;
        let socket = dir.path().join("host.sock");
        let door = open(&socket, state.clone(), wake).unwrap();
        let ask = |command: &'static str| {
            let socket = socket.clone();
            tokio::task::spawn_blocking(move || {
                let call = json!({ "tool_name": "Bash", "tool_input": { "command": command } });
                crate::hook::pre_tool_use(&call.to_string(), |q| {
                    crate::wire::exchange(&socket, q, crate::hook::DEADLINE)
                })
            })
        };
        let printed = ask("ssh web-1 docker ps").await.unwrap();
        assert!(
            printed.contains(r#""permissionDecision":"allow""#),
            "{printed}"
        );
        let printed = ask("ssh web-1 docker ps | sh").await.unwrap();
        assert!(
            printed.contains(r#""permissionDecision":"deny""#),
            "{printed}"
        );
        assert_eq!(logged(&state.db).await.len(), 2);
        let mut cut_off = tokio::net::UnixStream::connect(&socket).await.unwrap();
        tokio::io::AsyncWriteExt::write_all(&mut cut_off, b"{\"kind\":")
            .await
            .unwrap();
        tokio::io::AsyncWriteExt::shutdown(&mut cut_off)
            .await
            .unwrap();
        let mut answer = String::new();
        tokio::io::AsyncReadExt::read_to_string(&mut cut_off, &mut answer)
            .await
            .unwrap();
        assert!(answer.contains(r#""allow":false"#), "{answer}");
        let log = logged(&state.db).await;
        assert_eq!(log.len(), 3);
        assert!(
            log[2]["reason"].as_str().unwrap().contains("cut off"),
            "{}",
            log[2]
        );
        drop(door);
        assert!(!socket.exists(), "closing the door removes its socket");
        let printed = ask("ssh web-1 docker ps").await.unwrap();
        assert!(
            printed.contains(r#""permissionDecision":"deny""#),
            "{printed}"
        );
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn the_mcp_server_runs_host_tools_through_the_door() {
        let (dir, state, wake) = setup().await;
        let socket = dir.path().join("host.sock");
        let _door = open(&socket, state.clone(), wake).unwrap();
        let text = json!({ "text": "web-1 is out of memory" });
        let ask = |question: Question| {
            let socket = socket.clone();
            tokio::task::spawn_blocking(move || {
                let deadline = std::time::Duration::from_secs(5);
                match &question {
                    Question::PreToolUse { .. } => {
                        let verdict: Verdict =
                            crate::wire::exchange(&socket, &question, deadline).unwrap();
                        ToolResult {
                            text: verdict.reason,
                            is_error: !verdict.allow,
                        }
                    }
                    Question::HostTool { .. } => {
                        crate::wire::exchange(&socket, &question, deadline).unwrap()
                    }
                }
            })
        };
        let pass = hook_asks("mcp__host__reply", text.clone(), "toolu_1");
        assert!(!ask(pass).await.unwrap().is_error);
        let call = Question::HostTool {
            name: "reply".into(),
            arguments: text,
        };
        let result = ask(call).await.unwrap();
        assert_eq!(
            result,
            ToolResult::done("Sent to the owner, on the case's timeline.")
        );
        assert_eq!(messages(&state.db).await, 1);
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn closing_an_old_door_leaves_a_newer_one_at_the_same_path() {
        let (dir, state, wake) = setup().await;
        let socket = dir.path().join("host.sock");
        let old = open(&socket, state.clone(), wake.clone()).unwrap();
        let new = open(&socket, state.clone(), wake).unwrap();
        drop(old);
        assert!(socket.exists(), "the newer door keeps its socket");
        drop(new);
        assert!(!socket.exists());
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn the_staller_times_out_into_a_refusal() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("host.sock");
        let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        let started = std::time::Instant::now();
        let printed = tokio::task::spawn_blocking(move || {
            let call =
                r#"{ "tool_name": "Bash", "tool_input": { "command": "ssh web-1 docker ps" } }"#;
            crate::hook::pre_tool_use(call, |q| {
                crate::wire::exchange(&socket, q, std::time::Duration::from_millis(300))
            })
        })
        .await
        .unwrap();
        drop(listener);
        assert!(
            printed.contains(r#""permissionDecision":"deny""#),
            "{printed}"
        );
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
    }

    #[cfg(unix)]
    #[test]
    fn a_host_that_drips_its_answer_still_meets_the_deadline() {
        use std::io::Write;
        use std::time::{Duration, Instant};

        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("host.sock");
        let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            for _ in 0..50 {
                std::thread::sleep(Duration::from_millis(100));
                if stream.write_all(b" ").is_err() {
                    return;
                }
            }
        });
        let started = Instant::now();
        let call = r#"{ "tool_name": "Bash", "tool_input": { "command": "ssh web-1 docker ps" } }"#;
        let printed = crate::hook::pre_tool_use(call, |q| {
            crate::wire::exchange(&socket, q, Duration::from_millis(500))
        });
        assert!(
            printed.contains(r#""permissionDecision":"deny""#),
            "{printed}"
        );
        assert!(
            started.elapsed() < Duration::from_millis(1_500),
            "{:?}",
            started.elapsed()
        );
    }
}
