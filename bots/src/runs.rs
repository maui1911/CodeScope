//! Running an action: a run is queued by `act` or by an approved proposal, recorded as started
//! (the intent) before its runner begins and as finished (the result) after, and a run that
//! started and never finished — the host died in between — is an *unknown outcome* that needs
//! the owner, unless its action is idempotent. See `docs/bots/README.md` §5.4 and §5.10, and
//! `docs/bots/security.md` R5.

use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::process::Stdio;
use std::time::Duration;

use anyhow::Result;
use codescope_bots_proto::{AskOption, CaseStatus};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::cases::{self, Asker, HostPurpose, NewAsk};
use crate::evidence;
use crate::origin::Origin;
use crate::reads::clip;
use crate::router;
use crate::store::{self, case_ref};
use crate::time::Millis;
use crate::wakes;

/// How many times the host starts an idempotent run that a restart interrupted.
pub const ATTEMPTS: i64 = 3;

/// How long a run may take before the host stops it.
pub const TIMEOUT: Duration = Duration::from_secs(5 * 60);

/// The account an `ssh-exec` action logs in as.
pub const ACTOR: &str = "bot-actor";

/// `r_<id>`.
pub fn run_ref(id: i64) -> String {
    format!("r_{id}")
}

/// A queued run, as the host takes it to start.
#[derive(Debug, Clone, PartialEq)]
pub struct Started {
    /// Its id.
    pub id: i64,
    /// The case it is for.
    pub case: i64,
    /// What runs: `action`, `input`, `host` for `ssh-exec`, `argv` and `commits`.
    pub body: Value,
    /// The runner's kind, from the catalog the run was queued under.
    pub runner: String,
}

/// What a runner returned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ran {
    /// The exit code; `None` when the run did not finish on its own.
    pub exit_code: Option<i32>,
    /// What it printed, stdout then stderr.
    pub output: String,
    /// Why it could not be run or was stopped, when it was not run to its end.
    pub error: Option<String>,
    /// Whether it may have taken effect though it did not end: stopped at its time limit.
    pub uncertain: bool,
}

/// Queues `body`, the resolved action (`Resolved` with `commits`), for `bot` on `case`. A
/// proposal's run names it.
#[allow(clippy::too_many_arguments)]
pub fn queue(
    conn: &Connection,
    case: i64,
    bot: &str,
    wake: Option<i64>,
    proposal: Option<i64>,
    body: &Value,
    runner: &str,
    idempotent: bool,
    now: Millis,
) -> Result<i64> {
    conn.execute(
        "INSERT INTO runs (case_id, bot, wake_id, proposal_id, action, body, runner, idempotent,
                           status, queued_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'queued', ?9)",
        params![
            case,
            bot,
            wake,
            proposal,
            body["action"].as_str().unwrap_or_default(),
            body.to_string(),
            runner,
            idempotent,
            now
        ],
    )?;
    let id = conn.last_insert_rowid();
    let mut entry = summary(id, body, "queued");
    if let Some(proposal) = proposal {
        entry["proposal"] = json!(crate::proposals::proposal_ref(proposal));
    }
    cases::timeline(conn, case, "action", entry, now)?;
    store::log(
        conn,
        now,
        "run.queued",
        json!({ "run": run_ref(id), "case": case_ref(case), "action": body["action"] }),
    )?;
    Ok(id)
}

fn summary(id: i64, body: &Value, status: &str) -> Value {
    let mut entry = json!({ "run": run_ref(id), "action": body["action"], "argv": body["argv"],
                            "status": status });
    if let Some(host) = body.get("host") {
        entry["host"] = host.clone();
    }
    entry
}

/// Takes the oldest queued run and records that it starts — the intent — so a restart before
/// its result finds it. A run queued under a bots repo commit other than `commit` does not start:
/// what was approved or allowed was the policy at that commit, so it goes back to its bot.
pub fn take(conn: &Connection, commit: Option<&str>, now: Millis) -> Result<Option<Started>> {
    loop {
        let row = conn
            .query_row(
                "SELECT id, case_id, body, runner FROM runs WHERE status = 'queued'
                 ORDER BY id LIMIT 1",
                [],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                    ))
                },
            )
            .optional()?;
        let Some((id, case, body, runner)) = row else {
            return Ok(None);
        };
        let body: Value = serde_json::from_str(&body)?;
        let queued_under = body["commits"]["bots"].as_str();
        if queued_under != commit {
            let why = format!(
                "the bots repo moved on from {} to {} since it was queued, so its policy may \
                 differ; nothing ran. Propose or act again if it is still needed",
                queued_under.unwrap_or("no commit"),
                commit.unwrap_or("no commit")
            );
            end(conn, id, "stale", None, "", Some(&why), now)?;
            continue;
        }
        conn.execute(
            "UPDATE runs SET status = 'running', started_at = ?2, attempts = attempts + 1
             WHERE id = ?1",
            params![id, now],
        )?;
        cases::timeline(conn, case, "action", summary(id, &body, "running"), now)?;
        store::log(
            conn,
            now,
            "run.started",
            json!({ "run": run_ref(id), "case": case_ref(case), "argv": body["argv"] }),
        )?;
        return Ok(Some(Started {
            id,
            case,
            body,
            runner,
        }));
    }
}

/// Records what run `id` returned — the result — and wakes its bot with it.
pub fn finish(conn: &Connection, id: i64, ran: &Ran, now: Millis) -> Result<()> {
    if ran.uncertain {
        let error = ran.error.as_deref();
        end(conn, id, "unknown", ran.exit_code, &ran.output, error, now)?;
        let case: i64 =
            conn.query_row("SELECT case_id FROM runs WHERE id = ?1", [id], |row| row.get(0))?;
        return ask_owner(conn, id, case, now);
    }
    let status = if ran.error.is_none() && ran.exit_code == Some(0) {
        "done"
    } else {
        "failed"
    };
    end(conn, id, status, ran.exit_code, &ran.output, ran.error.as_deref(), now)
}

fn end(
    conn: &Connection,
    id: i64,
    status: &str,
    exit_code: Option<i32>,
    output: &str,
    error: Option<&str>,
    now: Millis,
) -> Result<()> {
    let clipped = output.chars().count() > evidence::OUTPUT_MAX;
    let output = clip(output, evidence::OUTPUT_MAX);
    conn.execute(
        "UPDATE runs SET status = ?2, finished_at = ?3, exit_code = ?4, output = ?5, error = ?6
         WHERE id = ?1",
        params![id, status, now, exit_code, output, error],
    )?;
    let (case, bot, body): (i64, String, String) = conn.query_row(
        "SELECT case_id, bot, body FROM runs WHERE id = ?1",
        [id],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    let body: Value = serde_json::from_str(&body)?;
    let mut entry = summary(id, &body, status);
    entry["exit_code"] = json!(exit_code);
    entry["output"] = json!(output);
    entry["clipped"] = json!(clipped);
    if let Some(error) = error {
        entry["error"] = json!(error);
    }
    cases::timeline(conn, case, "action", entry.clone(), now)?;
    store::log(
        conn,
        now,
        "run.finished",
        json!({ "run": run_ref(id), "case": case_ref(case), "status": status,
                "exit_code": exit_code }),
    )?;
    let external_id = format!("run/{}/{status}", run_ref(id));
    wake_with(conn, case, &bot, &external_id, "action.finished", entry, now)
}

fn wake_with(
    conn: &Connection,
    case: i64,
    bot: &str,
    external_id: &str,
    kind: &str,
    data: Value,
    now: Millis,
) -> Result<()> {
    let Some(found) = cases::get(conn, case)? else {
        return Ok(());
    };
    if found.status == CaseStatus::Resolved {
        return Ok(());
    }
    let subject = router::codescope_subject(case);
    let event =
        router::record_host_event(conn, external_id, kind, &subject, Origin::Machine, data, now)?;
    wakes::enqueue(conn, case, bot, event, None, found.priority, false, now)?;
    Ok(())
}

/// After a restart: a run that started and has no result ran or did not, and the host cannot
/// tell. An idempotent one starts again, [`ATTEMPTS`] times at most; any other is an *unknown
/// outcome*, and the host asks the owner on its case. Returns the runs queued again.
pub fn recover(conn: &Connection, now: Millis) -> Result<Vec<i64>> {
    let interrupted: Vec<(i64, i64, bool, i64)> = {
        let mut stmt = conn.prepare(
            "SELECT id, case_id, idempotent, attempts FROM runs WHERE status = 'running'
             ORDER BY id",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    let mut again = Vec::new();
    for (id, case, idempotent, attempts) in interrupted {
        if idempotent && attempts < ATTEMPTS {
            conn.execute("UPDATE runs SET status = 'queued' WHERE id = ?1", [id])?;
            store::log(
                conn,
                now,
                "run.retried",
                json!({ "run": run_ref(id), "case": case_ref(case), "attempts": attempts }),
            )?;
            again.push(id);
            continue;
        }
        let why = if idempotent {
            format!("the host stopped during each of its {attempts} tries")
        } else {
            "the host stopped while it ran, and running it again might do it twice".to_string()
        };
        end(conn, id, "unknown", None, "", Some(&why), now)?;
        ask_owner(conn, id, case, now)?;
    }
    Ok(again)
}

fn ask_owner(conn: &Connection, id: i64, case: i64, now: Millis) -> Result<()> {
    if cases::get(conn, case)?.is_none_or(|c| c.status == CaseStatus::Resolved) {
        return Ok(());
    }
    if cases::open_host_ask(conn, case, HostPurpose::UnknownOutcome)?.is_some() {
        return Ok(());
    }
    let body: String = conn.query_row("SELECT body FROM runs WHERE id = ?1", [id], |r| r.get(0))?;
    let body: Value = serde_json::from_str(&body)?;
    let argv: Vec<&str> = body["argv"]
        .as_array()
        .map(|words| words.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let place = body["host"].as_str().map(|h| format!(" on {h}")).unwrap_or_default();
    let question = format!(
        "The host stopped while it ran {}{place}: {}. Whether it took effect is unknown, and the \
         host does not run it again by itself. Did it?",
        run_ref(id),
        clip(&argv.join(" "), 300)
    );
    let option = |key: &str, label: &str, detail: &str| AskOption {
        key: key.into(),
        label: label.into(),
        detail: detail.into(),
        recommended: false,
    };
    cases::open_ask(
        conn,
        &NewAsk {
            case,
            asker: Asker::Host(HostPurpose::UnknownOutcome),
            question: &question,
            options: vec![
                option("A", "It did", "the bot carries on from there"),
                option("B", "It did not", "the bot looks again, and may propose it again"),
                option("C", "I'll look", "the bot waits for what you find"),
            ],
            expires_at: None,
            on_expiry: None,
        },
        now,
    )?;
    Ok(())
}

/// Carries out a run: a future that ends with what the runner returned.
pub trait Runner: Send + Sync {
    /// Runs `started`.
    fn run(&self, started: Started) -> Pin<Box<dyn Future<Output = Ran> + Send>>;
}

/// The host's own runner: `ssh-exec` over SSH to the server's `bot-actor` account, with the
/// actor key and the known hosts the host holds.
pub struct Ssh {
    /// The private key of the servers' `bot-actor` account.
    pub key: PathBuf,
    /// The host keys of the servers, as `ssh` takes them.
    pub known_hosts: PathBuf,
}

impl Runner for Ssh {
    fn run(&self, started: Started) -> Pin<Box<dyn Future<Output = Ran> + Send>> {
        let (key, known_hosts) = (self.key.clone(), self.known_hosts.clone());
        Box::pin(async move {
            if started.runner != "ssh-exec" {
                return failed(format!(
                    "the host does not run {} actions yet; nothing ran",
                    started.runner
                ));
            }
            let (Some(host), Some(action)) = (
                started.body["host"].as_str(),
                started.body["action"].as_str(),
            ) else {
                return failed("the run has no host or action; nothing ran".into());
            };
            // bot-actor builds the command from its own template, and runs it only when that
            // is the argv the host expects: the one approved or allowed.
            let input = json!({ "input": started.body["input"], "argv": started.body["argv"] })
                .to_string();
            let mut command = tokio::process::Command::new("ssh");
            command
                .args(ssh_args(&key, &known_hosts, host, action))
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true);
            match tokio::time::timeout(TIMEOUT, run_child(command, input)).await {
                Ok(ran) => ran,
                Err(_) => Ran {
                    uncertain: true,
                    ..failed(format!(
                        "stopped after {} minutes; whether it took effect is unknown",
                        TIMEOUT.as_secs() / 60
                    ))
                },
            }
        })
    }
}

/// The words after `ssh`: no agent, no password, only the known host keys, the actor account,
/// and the action's id as the command; its input and the argv the host expects go on stdin.
pub fn ssh_args(
    key: &std::path::Path,
    known_hosts: &std::path::Path,
    host: &str,
    action: &str,
) -> Vec<String> {
    let option = |text: &str| vec!["-o".to_string(), text.to_string()];
    let mut args = vec!["-i".to_string(), key.display().to_string()];
    for text in [
        "IdentitiesOnly=yes",
        "BatchMode=yes",
        "StrictHostKeyChecking=yes",
        &format!("UserKnownHostsFile={}", known_hosts.display()),
        "ConnectTimeout=10",
        "ForwardAgent=no",
        "ClearAllForwardings=yes",
    ] {
        args.extend(option(text));
    }
    args.extend(["-l".to_string(), ACTOR.to_string(), "--".to_string()]);
    args.extend([host.to_string(), action.to_string()]);
    args
}

fn failed(error: String) -> Ran {
    Ran {
        exit_code: None,
        output: String::new(),
        error: Some(error),
        uncertain: false,
    }
}

async fn run_child(mut command: tokio::process::Command, input: String) -> Ran {
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => return failed(format!("could not start ssh: {error}; nothing ran")),
    };
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(input.as_bytes()).await;
    }
    let (mut stdout, mut stderr) = (child.stdout.take(), child.stderr.take());
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let read_out = async {
        if let Some(pipe) = stdout.as_mut() {
            let _ = pipe.take(1 << 20).read_to_end(&mut out).await;
        }
    };
    let read_err = async {
        if let Some(pipe) = stderr.as_mut() {
            let _ = pipe.take(1 << 20).read_to_end(&mut err).await;
        }
    };
    tokio::join!(read_out, read_err);
    let status = match child.wait().await {
        Ok(status) => status,
        Err(error) => return failed(format!("waiting for ssh: {error}")),
    };
    let mut output = String::from_utf8_lossy(&out).into_owned();
    output.push_str(&String::from_utf8_lossy(&err));
    Ran {
        exit_code: status.code(),
        output,
        error: None,
        uncertain: false,
    }
}

/// Starts queued runs one at a time until `stopping` turns true: each one's intent is recorded
/// before `runner` begins it, and its result, with the host's secrets and anything shaped like a
/// secret held back, after.
pub async fn serve(
    state: crate::api::AppState,
    runner: std::sync::Arc<dyn Runner>,
    secrets: impl Fn() -> Vec<String> + Send + 'static,
    mut stopping: tokio::sync::watch::Receiver<bool>,
    every: Duration,
) {
    loop {
        loop {
            if *stopping.borrow() {
                return;
            }
            let now = state.now();
            let taken = state
                .db
                .write(move |tx| {
                    let commit = crate::sync::accepted(tx)?;
                    take(tx, commit.as_deref(), now)
                })
                .await;
            let started = match taken {
                Ok(Some(started)) => started,
                Ok(None) => break,
                Err(error) => {
                    eprintln!("codescope-bots: starting a run: {error:#}");
                    break;
                }
            };
            let id = started.id;
            let mut ran = runner.run(started).await;
            let output = secrets()
                .iter()
                .filter(|secret| !secret.is_empty())
                .fold(ran.output, |output, secret| output.replace(secret.as_str(), "[secret]"));
            ran.output = evidence::without_secret_shapes(&output);
            let now = state.now();
            if let Err(error) = state.db.write(move |tx| finish(tx, id, &ran, now)).await {
                eprintln!("codescope-bots: recording {}: {error:#}", run_ref(id));
            }
        }
        tokio::select! {
            _ = tokio::time::sleep(every) => {}
            _ = stopping.wait_for(|stop| *stop) => return,
        }
    }
}

#[cfg(test)]
mod tests;
