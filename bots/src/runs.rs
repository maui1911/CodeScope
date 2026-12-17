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
use codescope_bots_proto::{AskOption, CaseKind, CaseStatus, Priority};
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
    /// `action`, or `check`: the run that pins a proposal's repository and runs its check.
    pub kind: String,
}

/// The most characters the bot is told of what came of one item of a list, and of its input; its
/// entry on the case holds the rest. The first of these with which the event stays within
/// [`LIST_TOLD_MAX`] counts.
const TOLD_MAX: [usize; 4] = [240, 120, 60, 30];

/// The most bytes of the event that ends a list, as the bot reads it. Less than what a wake
/// shows of one event, so that no item falls off its end.
const LIST_TOLD_MAX: usize = 12 * 1024;

/// What a runner returned.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Ran {
    /// The exit code; `None` when the run did not finish on its own.
    pub exit_code: Option<i32>,
    /// What it printed, stdout then stderr.
    pub output: String,
    /// Why it could not be run or was stopped, when it was not run to its end.
    pub error: Option<String>,
    /// Whether it may have taken effect though it did not end: stopped at its time limit.
    pub uncertain: bool,
    /// The commit of the action's repository it ran from, for an `ansible` run.
    pub pinned: Option<String>,
    /// Whether the runner found it is no longer what was approved, so ran nothing.
    pub stale: bool,
}

/// What a check run puts on its proposal: the check's output, cut as a case shows it, and the
/// digest of all of it, which the check just before the run must match.
pub fn check_view(output: &str) -> Value {
    json!({ "output": clip(output, evidence::OUTPUT_MAX),
            "clipped": output.chars().count() > evidence::OUTPUT_MAX,
            "digest": crate::proposals::digest(output) })
}

/// `output` without the host's `secrets` and without a line shaped like a secret: what a case
/// and a check's digest see.
pub fn redact(output: &str, secrets: &[String]) -> String {
    let output = secrets
        .iter()
        .filter(|secret| !secret.is_empty())
        .fold(output.to_string(), |output, secret| output.replace(secret.as_str(), "[secret]"));
    evidence::without_secret_shapes(&output)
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
    let ids = Ids { case, bot, wake, proposal };
    put(conn, "action", &ids, body, runner, idempotent, now)
}

/// Queues the check run of proposal `proposal`, which is `checking` till it ends: it pins the
/// commit of the action's repository and, when the action checks first, runs the check. Nothing
/// it does changes a server, so a restart starts it again.
#[allow(clippy::too_many_arguments)]
pub fn queue_check(
    conn: &Connection,
    case: i64,
    bot: &str,
    wake: Option<i64>,
    proposal: i64,
    body: &Value,
    runner: &str,
    now: Millis,
) -> Result<i64> {
    let ids = Ids { case, bot, wake, proposal: Some(proposal) };
    put(conn, "check", &ids, body, runner, true, now)
}

struct Ids<'a> {
    case: i64,
    bot: &'a str,
    wake: Option<i64>,
    proposal: Option<i64>,
}

fn put(
    conn: &Connection,
    kind: &str,
    ids: &Ids,
    body: &Value,
    runner: &str,
    idempotent: bool,
    now: Millis,
) -> Result<i64> {
    let Ids { case, bot, wake, proposal } = *ids;
    conn.execute(
        "INSERT INTO runs (case_id, bot, wake_id, proposal_id, action, body, runner, idempotent,
                           status, queued_at, kind)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'queued', ?9, ?10)",
        params![
            case,
            bot,
            wake,
            proposal,
            body["action"].as_str().unwrap_or_default(),
            body.to_string(),
            runner,
            idempotent,
            now,
            kind
        ],
    )?;
    let id = conn.last_insert_rowid();
    let mut entry = summary(id, kind, body, "queued");
    if let Some(proposal) = proposal {
        entry["proposal"] = json!(crate::proposals::proposal_ref(proposal));
    }
    // The approval says what of a list goes out, so only what came of each item follows.
    if body.get("list").is_none() {
        cases::timeline(conn, case, "action", entry, now)?;
    }
    store::log(
        conn,
        now,
        "run.queued",
        json!({ "run": run_ref(id), "case": case_ref(case), "action": body["action"] }),
    )?;
    Ok(id)
}

fn conversation_of(ticket: &Value) -> String {
    match ticket["number"].as_u64() {
        Some(number) => format!("#{number}"),
        None => format!(
            "{} {}",
            ticket["connector"].as_str().unwrap_or_default(),
            ticket["conversation"]
        ),
    }
}

fn summary(id: i64, kind: &str, body: &Value, status: &str) -> Value {
    let mut entry = json!({ "run": run_ref(id), "action": body["action"], "argv": body["argv"],
                            "status": status });
    if let Some(host) = body.get("host") {
        entry["host"] = host.clone();
    }
    if let Some(repo) = body["repo"]["name"].as_str() {
        entry["repo"] = json!(repo);
    }
    if let Some(mail) = body.get("mail") {
        entry["to"] = mail["to"].clone();
        entry["message_id"] = mail["message_id"].clone();
    }
    if let Some(ticket) = body.get("ticket") {
        entry["conversation"] = json!(conversation_of(ticket));
        if let Some(to) = ticket["to"].as_str() {
            entry["to"] = json!(to);
        }
    }
    if let Some(request) = body.get("request") {
        entry["service"] = request["title"].clone();
    }
    if let Some(list) = body.get("list") {
        entry["item"] = list["item"].clone();
        entry["of"] = list["of"].clone();
    }
    if kind == "check" {
        entry["check"] = json!(true);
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
                // Not the next of a list while one of it has no outcome on record: that one may
                // end as unknown, which stops the list. A restart settles it.
                "SELECT id, case_id, body, runner, kind FROM runs WHERE status = 'queued'
                 AND NOT EXISTS (SELECT 1 FROM runs AS other WHERE other.status = 'running'
                                 AND other.proposal_id = runs.proposal_id)
                 ORDER BY id LIMIT 1",
                [],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, String>(4)?,
                    ))
                },
            )
            .optional()?;
        let Some((id, case, body, runner, kind)) = row else {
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
            end(conn, id, "stale", &refused(why), now)?;
            continue;
        }
        conn.execute(
            "UPDATE runs SET status = 'running', started_at = ?2, attempts = attempts + 1
             WHERE id = ?1",
            params![id, now],
        )?;
        if body.get("list").is_none() {
            cases::timeline(conn, case, "action", summary(id, &kind, &body, "running"), now)?;
        }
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
            kind,
        }));
    }
}

/// Records what run `id` returned — the result — and wakes its bot with it.
pub fn finish(conn: &Connection, id: i64, ran: &Ran, now: Millis) -> Result<()> {
    let ended = ran.error.is_none() && ran.exit_code == Some(0) && !ran.stale && !ran.uncertain;
    let kind: String = conn.query_row("SELECT kind FROM runs WHERE id = ?1", [id], |r| r.get(0))?;
    if kind == "check" {
        // A check changes nothing, so a check that did not end is one that failed.
        return end(conn, id, if ended { "done" } else { "failed" }, ran, now);
    }
    if ran.uncertain {
        end(conn, id, "unknown", ran, now)?;
        let case: i64 =
            conn.query_row("SELECT case_id FROM runs WHERE id = ?1", [id], |row| row.get(0))?;
        return ask_owner(conn, id, case, now);
    }
    let status = match (ran.stale, ended) {
        (true, _) => "stale",
        (false, true) => "done",
        (false, false) => "failed",
    };
    end(conn, id, status, ran, now)
}

fn refused(why: String) -> Ran {
    Ran {
        error: Some(why),
        ..Ran::default()
    }
}

fn end(conn: &Connection, id: i64, status: &str, ran: &Ran, now: Millis) -> Result<()> {
    let Ran {
        exit_code,
        output: full,
        error,
        pinned,
        ..
    } = ran;
    let clipped = full.chars().count() > evidence::OUTPUT_MAX;
    let output = clip(full, evidence::OUTPUT_MAX);
    conn.execute(
        "UPDATE runs SET status = ?2, finished_at = ?3, exit_code = ?4, output = ?5, error = ?6,
                         pinned = ?7
         WHERE id = ?1",
        params![id, status, now, exit_code, output, error, pinned],
    )?;
    type Row = (i64, String, String, String, Option<i64>, Option<i64>);
    let (case, bot, body, kind, proposal, wake): Row = conn.query_row(
        "SELECT case_id, bot, body, kind, proposal_id, wake_id FROM runs WHERE id = ?1",
        [id],
        |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?))
        },
    )?;
    let body: Value = serde_json::from_str(&body)?;
    let mut entry = summary(id, &kind, &body, status);
    entry["exit_code"] = json!(exit_code);
    entry["output"] = json!(output);
    entry["clipped"] = json!(clipped);
    if let Some(error) = error {
        entry["error"] = json!(error);
    }
    if let Some(pinned) = pinned {
        entry["pinned"] = json!(pinned);
    }
    cases::timeline(conn, case, "action", entry.clone(), now)?;
    if kind == "check"
        && let Some(proposal) = proposal
    {
        if let (true, Some(pinned)) = (status == "done", pinned) {
            // The check is on the ask now, for the owner; the bot has nothing to do till then.
            let check = (body["check_first"] == json!(true)).then(|| check_view(full));
            crate::proposals::checked(conn, proposal, pinned, check, now)?;
            store::log(
                conn,
                now,
                "run.finished",
                json!({ "run": run_ref(id), "case": case_ref(case), "status": status }),
            )?;
            return Ok(());
        }
        // A check of a proposal no longer checked, such as one the owner edited since, tells
        // no one: its ask carries the edit, with a check of its own.
        if !crate::proposals::check_failed(conn, proposal, now)? {
            store::log(
                conn,
                now,
                "run.finished",
                json!({ "run": run_ref(id), "case": case_ref(case), "status": status,
                        "superseded": true }),
            )?;
            return Ok(());
        }
    }
    store::log(
        conn,
        now,
        "run.finished",
        json!({ "run": run_ref(id), "case": case_ref(case), "status": status,
                "exit_code": exit_code }),
    )?;
    if let (Some(_), Some(list)) = (body.get("list"), proposal) {
        return item_ended(conn, (case, &bot), (id, status), list, now);
    }
    let external_id = format!("run/{}/{status}", run_ref(id));
    // The next wake reads its history against instructions written after it: the wake that
    // queued the run tells the bot this result is of its own act, not of a second one.
    let mut event = entry;
    if let Some(wake) = wake {
        event["queued_by"] = json!(store::wake_ref(wake));
    }
    wake_with(conn, case, &bot, &external_id, "action.finished", event, now)
}

/// Run `id`, of an item of the list `list`, ended as `status`. After an unknown outcome the rest
/// of the list does not go out: the service may be in trouble, and the owner settles one at a
/// time. The bot hears of a list once, when all of it ended.
fn item_ended(
    conn: &Connection,
    (case, bot): (i64, &str),
    (id, status): (i64, &str),
    list: i64,
    now: Millis,
) -> Result<()> {
    let waiting = || -> Result<Vec<i64>> {
        let mut stmt = conn.prepare(
            "SELECT id FROM runs WHERE proposal_id = ?1 AND status IN ('queued', 'running')
             ORDER BY id",
        )?;
        let rows = stmt.query_map([list], |row| row.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    };
    let rest = waiting()?;
    if status == "unknown" && !rest.is_empty() {
        // The last of these tells the bot.
        for run in rest {
            let why = format!(
                "whether {}, before it on the list, was done is unknown, so the host stopped there",
                run_ref(id)
            );
            end(conn, run, "stale", &refused(why), now)?;
        }
        return Ok(());
    }
    if !rest.is_empty() {
        return Ok(());
    }
    let mut stmt = conn.prepare(
        "SELECT id, body, status, output, error FROM runs WHERE proposal_id = ?1 ORDER BY id",
    )?;
    let rows = stmt.query_map([list], |row| {
        Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?))
    })?;
    let runs: Vec<Row> = rows.collect::<rusqlite::Result<_>>()?;
    let proposal = crate::proposals::proposal_ref(list);
    let mut data = Value::Null;
    for most in TOLD_MAX {
        data = list_told(&runs, &proposal, most)?;
        if serde_json::to_string_pretty(&data)?.len() <= LIST_TOLD_MAX {
            break;
        }
    }
    wake_with(conn, case, bot, &format!("list/{proposal}"), "list.finished", data, now)
}

/// A run of a list: its id, body, status, output and error.
type Row = (i64, String, String, Option<String>, Option<String>);

/// What the bot is told of a list that ended, with `most` characters of each text.
fn list_told(runs: &[Row], proposal: &str, most: usize) -> Result<Value> {
    let (mut items, mut action) = (Vec::new(), Value::Null);
    for (run, body, status, output, error) in runs {
        let body: Value = serde_json::from_str(body)?;
        let input = body["input"].as_object().into_iter().flatten();
        let input: Vec<String> = input
            .map(|(name, value)| format!("{name}: {}", value.as_str().unwrap_or_default()))
            .collect();
        let came = error.as_deref().or(output.as_deref()).unwrap_or_default();
        items.push(json!({ "item": body["list"]["item"], "run": run_ref(*run), "status": status,
                           "input": clip(&input.join(", "), most),
                           "came": clip(came, most) }));
        action = body["action"].clone();
    }
    let done = runs.iter().filter(|(_, _, status, ..)| status == "done").count();
    Ok(json!({ "action": action, "approved": runs.len(), "done": done, "items": items,
               "proposal": proposal }))
}

pub(crate) fn wake_with(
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
    // In a chat the owner waits for what comes next, as for an answer.
    let priority = match found.kind {
        CaseKind::Chat => Priority::Urgent,
        _ => found.priority,
    };
    wakes::enqueue(conn, case, bot, event, None, priority, false, now)?;
    Ok(())
}

/// After a restart: a run that started and has no result ran or did not, and the host cannot
/// tell. An idempotent one starts again, [`ATTEMPTS`] times at most; any other is an *unknown
/// outcome*, and the host asks the owner on its case. Returns the runs queued again.
pub fn recover(conn: &Connection, now: Millis) -> Result<Vec<i64>> {
    let interrupted: Vec<(i64, i64, bool, i64, String)> = {
        let mut stmt = conn.prepare(
            "SELECT id, case_id, idempotent, attempts, kind FROM runs WHERE status = 'running'
             ORDER BY id",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?))
        })?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    let mut again = Vec::new();
    for (id, case, idempotent, attempts, kind) in interrupted {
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
        if kind == "check" {
            end(conn, id, "failed", &refused(why), now)?;
            continue;
        }
        end(conn, id, "unknown", &refused(why), now)?;
        ask_owner(conn, id, case, now)?;
    }
    Ok(again)
}

/// Asks the owner on `case` whether run `id` took effect, unless that case asks something of a run
/// already.
pub(crate) fn ask_owner(conn: &Connection, id: i64, case: i64, now: Millis) -> Result<()> {
    if cases::get(conn, case)?.is_none_or(|c| c.status == CaseStatus::Resolved) {
        return Ok(());
    }
    let purpose = HostPurpose::UnknownOutcome { run: Some(id) };
    if cases::open_host_ask(conn, case, purpose)?.is_some() {
        return Ok(());
    }
    let body: String = conn.query_row("SELECT body FROM runs WHERE id = ?1", [id], |r| r.get(0))?;
    let body: Value = serde_json::from_str(&body)?;
    let argv: Vec<&str> = body["argv"]
        .as_array()
        .map(|words| words.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let place = body["host"].as_str().map(|h| format!(" on {h}")).unwrap_or_default();
    let question = match (body.get("mail"), body.get("ticket")) {
        _ if body.get("request").is_some() => {
            let (own, why): (i64, Option<String>) =
                conn.query_row("SELECT case_id, error FROM runs WHERE id = ?1", [id], |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })?;
            // What the service said is outside text, which tainted the run's own case only.
            let why = if own == case { why } else { Some(format!("see {}", case_ref(own))) };
            let of = |name: &str| body["request"][name].as_str().unwrap_or_default().to_string();
            format!(
                "Whether {} took {}, {} ({} {}), is unknown: {}. Look for it there. The host does \
                 not send it again by itself. Was it done?",
                of("title"),
                run_ref(id),
                body["action"].as_str().unwrap_or_default(),
                of("method"),
                clip(&of("url"), 300),
                clip(why.as_deref().unwrap_or("it did not finish"), 300),
            )
        }
        _ if body["action"].as_str() == Some(crate::actions::BOARD_FILE) => {
            let why: Option<String> =
                conn.query_row("SELECT error FROM runs WHERE id = ?1", [id], |r| r.get(0))?;
            let input = |name: &str| body["input"][name].as_str().unwrap_or_default().to_string();
            format!(
                "Whether {} filed the issue {:?} in {} is unknown: {}. Look among that \
                 repository's issues for one whose text ends with \"{}\". The host does not file \
                 it again by itself. Was it filed?",
                run_ref(id),
                clip(&input("title"), 200),
                input("repo"),
                clip(why.as_deref().unwrap_or("it did not finish"), 300),
                crate::board::marker(&crate::devices::host_id(conn)?, case, id)
            )
        }
        (None, Some(ticket)) => {
            let why: Option<String> =
                conn.query_row("SELECT error FROM runs WHERE id = ?1", [id], |r| r.get(0))?;
            let why = clip(why.as_deref().unwrap_or("it did not finish"), 300);
            let (what, asked) = match ticket["kind"].as_str() {
                Some("note") => ("the note".to_string(), "Was it posted?"),
                _ => {
                    let to = ticket["to"].as_str().unwrap_or("the customer");
                    (format!("the reply to {to}"), "Did it go out?")
                }
            };
            format!(
                "Whether FreeScout took {}, {what} on conversation {}, is unknown: {why}. Look \
                 for it on that conversation in FreeScout. The host does not post it again by \
                 itself. {asked}",
                run_ref(id),
                conversation_of(ticket),
            )
        }
        (Some(mail), _) => {
            let why: Option<String> =
                conn.query_row("SELECT error FROM runs WHERE id = ?1", [id], |r| r.get(0))?;
            format!(
                "Whether the mail server took {}, the reply to {} (draft {}), is unknown: {}. Look \
                 for Message-ID <{}> in the server's log, or in Sent if the server files what it \
                 sends there. The host does not send it again by itself. Did it go out?",
                run_ref(id),
                mail["to"].as_str().unwrap_or_default(),
                mail["draft"],
                clip(why.as_deref().unwrap_or("it did not finish"), 300),
                mail["message_id"].as_str().unwrap_or_default()
            )
        }
        (None, None) => format!(
            "The host stopped while it ran {}{place}: {}. Whether it took effect is unknown, and \
             the host does not run it again by itself. Did it?",
            run_ref(id),
            clip(&argv.join(" "), 300)
        ),
    };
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
            asker: Asker::Host(purpose),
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
                Ok(ran) => ssh_ended(ran),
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

/// What `bot-actor` writes to stderr just before it starts the command.
const ACTOR_STARTED: &str = "bot-actor: running ";

/// What ssh's stderr says when it failed before the server started the command: nothing ran.
const SSH_BEFORE: &[&str] = &[
    "Connection timed out",
    "Connection refused",
    "No route to host",
    "Network is unreachable",
    "Could not resolve hostname",
    "banner exchange",
    "kex_exchange_identification",
    "Host key verification failed",
    "Permission denied",
    "Connection closed by",
    "no matching host key type",
];

/// What an `ssh-exec` run that ended means. ssh exits 255 for an error of its own: before the
/// session, nothing ran, and the run failed; after the command went out, a dropped connection
/// says nothing of whether it took effect, so its outcome is unknown (#649). Any other exit is
/// `bot-actor`'s or the command's.
pub(crate) fn ssh_ended(ran: Ran) -> Ran {
    if ran.exit_code != Some(255) || ran.error.is_some() {
        return ran;
    }
    // After bot-actor's sign the output may be the command's own, whatever it says.
    let started = ran.output.contains(ACTOR_STARTED);
    if !started && SSH_BEFORE.iter().any(|said| ran.output.contains(said)) {
        let why = "ssh could not reach the server, so nothing ran".to_string();
        return Ran { error: Some(why), ..ran };
    }
    let why = "ssh's connection ended after the command went out; whether it took effect is \
               unknown"
        .to_string();
    Ran { error: Some(why), uncertain: true, ..ran }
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

pub(crate) fn failed(error: String) -> Ran {
    refused(error)
}

/// Runs `command`, `input` on its stdin, and reads at most a MiB of each of its pipes.
pub(crate) async fn run_child(mut command: tokio::process::Command, input: String) -> Ran {
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => return failed(format!("could not start the runner: {error}; nothing ran")),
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
        Err(error) => {
            return Ran {
                uncertain: true,
                ..failed(format!("waiting for the runner: {error}"))
            };
        }
    };
    let mut output = String::from_utf8_lossy(&out).into_owned();
    output.push_str(&String::from_utf8_lossy(&err));
    Ran {
        exit_code: status.code(),
        output,
        ..Ran::default()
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
            // How to verify it, from the catalog it was taken under: the host may serve
            // another by now, and then it cannot say.
            let repo = state.repo();
            let verify = match started.body["action"].as_str() {
                _ if started.kind != "action" => Ok(None),
                _ if repo.commit.as_deref() != started.body["commits"]["bots"].as_str() => Err(()),
                Some(action) => Ok(repo.actions.get(action).and_then(|a| a.verify.clone())),
                None => Ok(None),
            };
            drop(repo);
            let mut ran = runner.run(started).await;
            ran.output = redact(&ran.output, &secrets());
            let now = state.now();
            let recorded = state.db.write(move |tx| {
                finish(tx, id, &ran, now)?;
                let status: String =
                    tx.query_row("SELECT status FROM runs WHERE id = ?1", [id], |r| r.get(0))?;
                match (&verify, status.as_str()) {
                    (Ok(Some(verify)), "done") => {
                        crate::verify::schedule(tx, id, verify, now)?;
                    }
                    (Err(()), "done") => crate::verify::unverifiable(
                        tx,
                        id,
                        "the bots repo moved on while it ran, so the host cannot say how to \
                         verify it",
                        now,
                    )?,
                    _ => {}
                }
                Ok(())
            });
            if let Err(error) = recorded.await {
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
