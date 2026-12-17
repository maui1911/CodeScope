//! The usage governor (`docs/bots/README.md` §5.6): bots share the owner's Claude plan, so the
//! host reads the plan's two windows and holds back what may not start now. Background work
//! starts below 60 % of the 5-hour window and 70 % of the week, normal below 85 % and 90 %, urgent
//! always. Without a fresh reading background work stops, unless `host.json` lets it run
//! (`background_without_reading`), and then only until a wake hears the plan is near a limit.
//! At a plan limit, or while the
//! subscription is signed out, every wake on it waits, and an urgent case gets the host's ask,
//! which can run it on the bot's fallback. A backend `host.json` puts on an API key
//! (`"auth": "api_key"`) is not governed by the plan.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::Result;
use codescope_bots_proto::{AskOption, Priority};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::api::AppState;
use crate::cases::{self, Asker, HostPurpose, NewAsk};
use crate::config::{Bot, HOST, Repo};
use crate::store::{self, case_ref, wake_ref};
use crate::time::{DAY, HOUR, MINUTE, Millis, rfc3339};
use crate::usage::{self, Reading};

/// How long a reading counts.
pub const FRESH: Millis = 15 * MINUTE;

/// How long a plan limit holds when no reading says when it resets: then a wake tries again.
pub const LIMIT_UNKNOWN: Millis = HOUR;

/// How often the plan is read.
pub const EVERY: Duration = Duration::from_secs(5 * 60);

/// The secret that holds the subscription's token.
const TOKEN: &str = crate::claude::TOKEN_SECRET;

/// The governor's state, kept in `host_meta` so a restart keeps it.
const KEY: &str = "governor";

/// The governor's state.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct State {
    /// The last reading of the plan.
    #[serde(default)]
    pub reading: Option<Reading>,
    /// Why the last read failed, with the host's secrets left out.
    #[serde(default)]
    pub unread: Option<String>,
    /// Until when the plan is used up.
    #[serde(default)]
    pub limit_until: Option<Millis>,
    /// When that limit showed: only a reading asked for later ends it early.
    #[serde(default)]
    pub limit_since: Option<Millis>,
    /// Since when the subscription is signed out.
    #[serde(default)]
    pub signed_out: Option<Millis>,
    /// The ask on the host case that says so.
    #[serde(default)]
    pub signed_out_ask: Option<i64>,
    /// Until when a wake heard the plan is near a limit (`allowed_warning`): background work that
    /// runs without a reading waits till then.
    #[serde(default)]
    pub warned_until: Option<Millis>,
}

/// Why a wake may not start now.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Hold {
    /// Background work, and the host has no fresh reading.
    NoReading,
    /// A window is past the ceiling of the wake's priority.
    Ceiling {
        /// `5-hour window` or `week`.
        window: &'static str,
        /// How full it is.
        percent: f64,
        /// The priority's ceiling on it.
        ceiling: f64,
    },
    /// The plan is used up until then.
    PlanLimit {
        /// When the host tries again.
        until: Millis,
    },
    /// The subscription is signed out.
    SignedOut,
    /// Background work without a reading, and a wake heard the plan is near a limit.
    Warned {
        /// When the plan said that window resets.
        until: Millis,
    },
}

impl Hold {
    /// Its name in `wakes.plan_hold`.
    pub fn key(&self) -> &'static str {
        match self {
            Hold::NoReading => "no_reading",
            Hold::Ceiling { .. } => "ceiling",
            Hold::PlanLimit { .. } => "plan_limit",
            Hold::SignedOut => "signed_out",
            Hold::Warned { .. } => "warned",
        }
    }

    /// Whether it holds urgent wakes too.
    pub fn stops_all(&self) -> bool {
        matches!(self, Hold::PlanLimit { .. } | Hold::SignedOut)
    }

    /// What it says about a wake of `priority`, at `now`.
    pub fn text(&self, priority: Priority, now: Millis) -> String {
        match self {
            Hold::NoReading => "background work waits: the host has no reading of the plan".into(),
            Hold::Ceiling { window, percent, ceiling } => format!(
                "{} work waits for the plan's {window} to be below {ceiling:.0} %; it is at \
                 {percent:.0} %",
                priority.as_str()
            ),
            Hold::PlanLimit { until } => {
                format!("waiting for the plan to reset at {}", clock(*until, now))
            }
            Hold::SignedOut => format!(
                "waiting: Claude Code is signed out, and the host's secret {TOKEN} needs a new \
                 token"
            ),
            Hold::Warned { until } => format!(
                "background work waits: a wake heard the plan is near a limit, until {}",
                clock(*until, now)
            ),
        }
    }
}

/// `14:20 UTC` for a time on the same day as `now`, `2026-12-14 14:20 UTC` for another.
pub fn clock(at: Millis, now: Millis) -> String {
    let text = rfc3339(at);
    if at.div_euclid(DAY) == now.div_euclid(DAY) {
        format!("{} UTC", &text[11..16])
    } else {
        format!("{} {} UTC", &text[..10], &text[11..16])
    }
}

/// The ceilings of `priority` on the 5-hour window and on the week; none for urgent work.
pub fn ceilings(priority: Priority) -> Option<(f64, f64)> {
    match priority {
        Priority::Background => Some((60.0, 70.0)),
        Priority::Normal => Some((85.0, 90.0)),
        Priority::Urgent => None,
    }
}

impl State {
    /// The reading, while it is fresh.
    pub fn fresh(&self, now: Millis) -> Option<&Reading> {
        self.reading.as_ref().filter(|reading| now - reading.at < FRESH)
    }

    /// Why a wake of `priority` on the subscription may not start at `now`, with background work
    /// held without a reading.
    pub fn hold(&self, priority: Priority, now: Millis) -> Option<Hold> {
        self.hold_with(priority, false, now)
    }

    /// Why a wake of `priority` on the subscription may not start at `now`. `without_reading`:
    /// whether the owner lets background work run when the host has no reading of the plan, or
    /// of one of its windows; it then waits only while a wake's warning holds.
    pub fn hold_with(
        &self,
        priority: Priority,
        without_reading: bool,
        now: Millis,
    ) -> Option<Hold> {
        if self.signed_out.is_some() {
            return Some(Hold::SignedOut);
        }
        if let Some(until) = self.limit_until.filter(|until| *until > now) {
            return Some(Hold::PlanLimit { until });
        }
        let (five_hour, week) = ceilings(priority)?;
        let background = priority == Priority::Background;
        let unread = || match self.warned_until.filter(|until| *until > now) {
            _ if !background => None,
            Some(until) if without_reading => Some(Hold::Warned { until }),
            None if without_reading => None,
            _ => Some(Hold::NoReading),
        };
        let Some(reading) = self.fresh(now) else {
            return unread();
        };
        let windows = [
            ("5-hour window", reading.five_hour, five_hour),
            ("week", reading.seven_day, week),
        ];
        // A window the reading lacks is no reading of it, which holds only background work.
        windows.into_iter().find_map(|(window, read, ceiling)| match read {
            None => unread(),
            Some(read) => (read.percent >= ceiling).then_some(Hold::Ceiling {
                window,
                percent: read.percent,
                ceiling,
            }),
        })
    }
}

/// Whether the plan governs `backend` of `host.json`: every backend but one on an API key.
pub fn governs(repo: &Repo, backend: &str) -> bool {
    let auth = repo.host.backends.get(backend).and_then(|b| b.get("auth"));
    auth.and_then(Value::as_str) != Some("api_key")
}

/// The backend a wake of `bot` runs on: its fallback when the owner chose it, else its agent.
pub fn backend_of(bot: &Bot, on_fallback: bool) -> Option<&str> {
    let choice = &bot.config.backend;
    if on_fallback { choice.fallback.as_deref() } else { Some(choice.agent.as_str()) }
}

/// The bot's fallback, when it has one the plan does not govern.
fn fallback_of<'a>(repo: &Repo, bot: &'a Bot) -> Option<&'a str> {
    backend_of(bot, true).filter(|fallback| !governs(repo, fallback))
}

/// The governor's state as stored.
pub fn load(conn: &Connection) -> Result<State> {
    let stored: Option<String> = conn
        .query_row("SELECT value FROM host_meta WHERE key = ?1", [KEY], |row| row.get(0))
        .optional()?;
    Ok(stored.and_then(|text| serde_json::from_str(&text).ok()).unwrap_or_default())
}

fn save(conn: &Connection, state: &State) -> Result<()> {
    conn.execute(
        "INSERT INTO host_meta (key, value) VALUES (?1, ?2)
         ON CONFLICT (key) DO UPDATE SET value = excluded.value",
        params![KEY, serde_json::to_string(state)?],
    )?;
    Ok(())
}

/// What ended a wake that the plan stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stopped {
    /// A plan window ran out.
    Limit,
    /// The subscription had no valid sign-in.
    SignedOut,
}

/// Records that the plan stopped a wake at `now`: until the plan resets, or a new token is in,
/// wakes on the subscription wait.
pub fn stopped(conn: &Connection, why: Stopped, now: Millis) -> Result<()> {
    let mut state = load(conn)?;
    match why {
        Stopped::SignedOut => {
            if state.signed_out.is_some() {
                return Ok(());
            }
            state.signed_out = Some(now);
            store::log(conn, now, "usage.signed_out", json!({ "since": rfc3339(now) }))?;
        }
        Stopped::Limit => {
            let until = limit_end(&state, now);
            state.limit_until = Some(until);
            state.limit_since = Some(now);
            store::log(conn, now, "usage.limit", json!({ "until": rfc3339(until) }))?;
        }
    }
    save(conn, &state)?;
    store::log(conn, now, "usage.updated", view(&state, now))?;
    Ok(())
}

/// When a plan limit that showed at `now` ends: the used-up window's reset, else the 5-hour
/// window's, else in an hour, when a wake tries again.
fn limit_end(state: &State, now: Millis) -> Millis {
    // A reset the wake heard from the plan itself (`heard`) stands.
    if let Some(until) = state.limit_until.filter(|until| *until > now) {
        return until;
    }
    let reading = state.fresh(now);
    let used_up = reading.and_then(Reading::used_up).and_then(|window| window.resets_at);
    let five_hour = reading.and_then(|r| r.five_hour).and_then(|window| window.resets_at);
    used_up.or(five_hour).filter(|at| *at > now).unwrap_or(now + LIMIT_UNKNOWN)
}

/// Takes in what a wake heard from the plan (Claude Code's `rate_limit_event`), at `now`:
/// `allowed_warning` holds background work that runs without a reading until `resets_at`,
/// `rejected` is a plan limit until then, `allowed` lifts the warning. Without a `resets_at`, an
/// hour. Only a subscription's wakes hear these; an API key's do not.
pub fn heard(
    conn: &Connection,
    status: &str,
    resets_at: Option<Millis>,
    now: Millis,
) -> Result<()> {
    let before = load(conn)?;
    let mut state = before.clone();
    let until = resets_at.filter(|at| *at > now).unwrap_or(now + LIMIT_UNKNOWN);
    match status {
        "allowed" => state.warned_until = None,
        "allowed_warning" => state.warned_until = Some(until),
        "rejected" => {
            state.limit_until = Some(until);
            state.limit_since = Some(now);
        }
        _ => return Ok(()),
    }
    if state == before {
        return Ok(());
    }
    save(conn, &state)?;
    store::log(conn, now, "usage.heard", json!({ "status": status, "until": rfc3339(until) }))?;
    store::log(conn, now, "usage.updated", view(&state, now))?;
    Ok(())
}

/// Wakes on the subscription may start again: a new token is in, or the owner says so.
fn signed_in(conn: &Connection, state: &mut State, now: Millis) -> Result<()> {
    state.signed_out = None;
    if let Some(ask) = state.signed_out_ask.take()
        && cases::ask_status(conn, ask)?.as_deref() == Some("open")
    {
        cases::withdraw_ask(conn, ask, HOST, now)?;
    }
    store::log(conn, now, "usage.signed_in", json!({}))?;
    save(conn, state)?;
    store::log(conn, now, "usage.updated", view(state, now))?;
    Ok(())
}

/// Notes the plan as a wake starts, to estimate the wake's share from the first reading after it
/// ends.
pub fn stamp_start(conn: &Connection, wake: i64, now: Millis) -> Result<()> {
    let state = load(conn)?;
    let Some(reading) = state.fresh(now) else {
        return Ok(());
    };
    conn.execute(
        "UPDATE wakes SET plan_before = ?2, week_before = ?3 WHERE id = ?1",
        params![wake, reading.five_hour.map(|w| w.percent), reading.seven_day.map(|w| w.percent)],
    )?;
    Ok(())
}

/// Takes a reading, or why there is none, in: a used-up window is a plan limit until it resets,
/// and each wake that ended before it gets its share. Logs `usage.updated` when the reading moved
/// a whole percent or the governor's state changed.
pub fn read(conn: &Connection, read: Result<Reading, String>, now: Millis) -> Result<()> {
    let before = load(conn)?;
    let mut state = before.clone();
    match read {
        Ok(reading) => {
            state.reading = Some(reading);
            state.unread = None;
            let reset = reading.used_up().and_then(|window| window.resets_at);
            // A reading asked for before the limit showed cannot tell that it ended.
            let after_it = state.limit_since.is_none_or(|since| reading.at > since);
            if let Some(until) = reset.filter(|at| *at > now) {
                state.limit_until = Some(until);
                state.limit_since = Some(reading.at);
            } else if state.limit_until.is_some() && reading.used_up().is_none() && after_it {
                state.limit_until = None;
                state.limit_since = None;
            }
            share(conn, &reading)?;
        }
        Err(why) => state.unread = Some(why),
    }
    if state.limit_until.is_some_and(|until| until <= now) {
        state.limit_until = None;
    }
    let whole = |state: &State| {
        state.reading.map(|r| {
            let percent = |w: Option<usage::Window>| w.map(|w| w.percent.floor() as i64);
            (percent(r.five_hour), percent(r.seven_day))
        })
    };
    let changed = whole(&before) != whole(&state)
        || before.unread.is_some() != state.unread.is_some()
        || before.limit_until != state.limit_until;
    save(conn, &state)?;
    if changed {
        store::log(conn, now, "usage.updated", view(&state, now))?;
    }
    Ok(())
}

/// Each stamped wake that ended before `reading` gets what the windows rose by since its start.
fn share(conn: &Connection, reading: &Reading) -> Result<()> {
    conn.execute(
        "UPDATE wakes SET plan_used = MAX(0, ?1 - plan_before), week_used = MAX(0, ?2 - week_before)
         WHERE plan_used IS NULL AND week_used IS NULL AND finished_at IS NOT NULL
           AND finished_at <= ?3 AND (plan_before IS NOT NULL OR week_before IS NOT NULL)",
        params![
            reading.five_hour.map(|w| w.percent),
            reading.seven_day.map(|w| w.percent),
            reading.at
        ],
    )?;
    Ok(())
}

/// The governor's state as `usage.updated` carries it.
pub fn view(state: &State, now: Millis) -> Value {
    let window = |w: Option<usage::Window>| {
        w.map(|w| json!({ "percent": w.percent, "resets_at": w.resets_at.map(rfc3339) }))
    };
    json!({
        "five_hour": state.reading.and_then(|r| window(r.five_hour)),
        "seven_day": state.reading.and_then(|r| window(r.seven_day)),
        "read_at": state.reading.map(|r| rfc3339(r.at)),
        "fresh": state.fresh(now).is_some(),
        "unread": state.unread,
        "limit_until": state.limit_until.map(rfc3339),
        "signed_out": state.signed_out.map(rfc3339),
        "warned_until": state.warned_until.filter(|until| *until > now).map(rfc3339),
    })
}

struct Waiting {
    wake: i64,
    case: i64,
    bot: String,
    priority: Priority,
    hold: Option<String>,
    asked: bool,
    on_fallback: bool,
}

fn queued(conn: &Connection) -> Result<Vec<Waiting>> {
    let mut stmt = conn.prepare(
        "SELECT id, case_id, bot, priority, plan_hold, plan_asked, on_fallback FROM wakes
         WHERE status = 'queued' ORDER BY id",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok((
            row.get(0)?,
            row.get(1)?,
            row.get(2)?,
            row.get::<_, String>(3)?,
            row.get(4)?,
            row.get(5)?,
            row.get(6)?,
        ))
    })?;
    let mut waiting = Vec::new();
    for row in rows {
        let (wake, case, bot, priority, hold, asked, on_fallback) = row?;
        let priority = store::decode(&priority, Priority::parse, "priority")?;
        waiting.push(Waiting { wake, case, bot, priority, hold, asked, on_fallback });
    }
    Ok(waiting)
}

/// Brings the queue in line with the governor at `now`, before the scheduler picks: each queued
/// wake on the subscription gets the hold the plan puts on it, which the scheduler leaves
/// waiting and its case shows once; an urgent wake the plan stops gets the host's ask, once; an
/// ask whose wake may run now is withdrawn; and a signed-out subscription has its ask on the host
/// case. `token_at` is when the token was last written: one newer than the sign-out ends it.
pub fn tend(conn: &Connection, repo: &Repo, token_at: Option<Millis>, now: Millis) -> Result<()> {
    let mut state = load(conn)?;
    if let Some(since) = state.signed_out {
        let answered = match state.signed_out_ask {
            Some(ask) => cases::ask_status(conn, ask)?.as_deref() == Some("answered"),
            None => false,
        };
        if answered || token_at.is_some_and(|at| at > since) {
            signed_in(conn, &mut state, now)?;
        }
    }
    if state.limit_until.is_some_and(|until| until <= now) {
        state.limit_until = None;
        save(conn, &state)?;
        store::log(conn, now, "usage.updated", view(&state, now))?;
    }
    if state.signed_out.is_some() {
        ask_for_a_token(conn, &mut state, now)?;
    }
    let mut stopped_urgent = Vec::new();
    for wake in queued(conn)? {
        let bot = repo.bots.get(&wake.bot);
        let backend = bot.and_then(|bot| backend_of(bot, wake.on_fallback));
        let governed = backend.is_some_and(|backend| governs(repo, backend));
        let without_reading = repo.host.background_without_reading;
        let hold = governed.then(|| state.hold_with(wake.priority, without_reading, now)).flatten();
        let key = hold.map(|hold| hold.key());
        if key != wake.hold.as_deref() {
            conn.execute("UPDATE wakes SET plan_hold = ?2 WHERE id = ?1", params![wake.wake, key])?;
            if let Some(hold) = hold {
                cases::timeline(
                    conn,
                    wake.case,
                    "governor",
                    json!({ "wake": wake_ref(wake.wake), "bot": wake.bot, "why": hold.key(),
                            "text": hold.text(wake.priority, now) }),
                    now,
                )?;
            }
        }
        let stops = hold.filter(|hold| hold.stops_all() && wake.priority == Priority::Urgent);
        if let (Some(hold), Some(bot)) = (stops, bot) {
            stopped_urgent.push(wake.wake);
            if !wake.asked {
                ask_the_owner(conn, repo, bot, &wake, hold, now)?;
            }
        }
    }
    withdraw_stale(conn, &stopped_urgent, now)
}

fn ask_the_owner(
    conn: &Connection,
    repo: &Repo,
    bot: &Bot,
    wake: &Waiting,
    hold: Hold,
    now: Millis,
) -> Result<()> {
    let why = match hold {
        Hold::PlanLimit { until } => format!("until {} (plan limit)", clock(until, now)),
        _ => "until the subscription has a new token (signed out)".to_string(),
    };
    let option = |key: &str, label: String, detail: &str| AskOption {
        key: key.into(),
        label,
        detail: detail.into(),
        recommended: false,
    };
    let mut options = Vec::new();
    if let Some(fallback) = fallback_of(repo, bot) {
        options.push(option(
            "A",
            format!("Run it on {fallback} now"),
            "The wake runs at once on the API key, which is paid by use.",
        ));
    }
    options.push(option("B", "Wait".into(), "It runs as soon as the plan lets it."));
    options.push(option(
        "C",
        "I'll look myself".into(),
        "The host drops this wake; the next event on the case wakes the bot again.",
    ));
    let question = format!("{} cannot run {why}, and this case is urgent.", bot.config.name);
    let purpose = HostPurpose::PlanWait { wake: wake.wake };
    let new = NewAsk {
        case: wake.case,
        asker: Asker::Host(purpose),
        question: &question,
        options,
        expires_at: None,
        on_expiry: None,
    };
    cases::open_ask(conn, &new, now)?;
    conn.execute("UPDATE wakes SET plan_asked = 1 WHERE id = ?1", [wake.wake])?;
    Ok(())
}

/// Withdraws the host's plan asks whose wake no longer waits on the plan.
fn withdraw_stale(conn: &Connection, stopped: &[i64], now: Millis) -> Result<()> {
    let open: Vec<(i64, Option<i64>)> = {
        let mut stmt = conn.prepare(
            "SELECT id, wake_id FROM asks WHERE status = 'open' AND asker = ?1 AND purpose = ?2",
        )?;
        let rows =
            stmt.query_map(params![HOST, "plan_wait"], |row| Ok((row.get(0)?, row.get(1)?)))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    for (ask, wake) in open {
        if wake.is_none_or(|wake| !stopped.contains(&wake)) {
            cases::withdraw_ask(conn, ask, HOST, now)?;
        }
    }
    Ok(())
}

fn ask_for_a_token(conn: &Connection, state: &mut State, now: Millis) -> Result<()> {
    if let Some(ask) = state.signed_out_ask
        && cases::ask_status(conn, ask)?.as_deref() == Some("open")
    {
        return Ok(());
    }
    let case = cases::host_case(conn, now)?;
    let question = format!(
        "Claude Code is signed out, so no bot on the subscription runs. Run `claude setup-token` \
         and put the token it prints in the host's secret {TOKEN}; the host notices a new one by \
         itself."
    );
    let new = NewAsk {
        case,
        asker: Asker::Host(HostPurpose::SignedOut),
        question: &question,
        options: vec![AskOption {
            key: "A".into(),
            label: "It's in".into(),
            detail: "Wakes start again; a wake that still finds no sign-in asks again.".into(),
            recommended: false,
        }],
        expires_at: None,
        on_expiry: None,
    };
    state.signed_out_ask = Some(cases::open_ask(conn, &new, now)?);
    save(conn, state)
}

/// Follows the owner's answer to the host's ask about `wake`: A runs it on the fallback, C drops
/// it, anything else lets it wait.
pub(crate) fn answered(conn: &Connection, wake: i64, answer: &Value, now: Millis) -> Result<()> {
    let row: Option<(i64, String)> = conn
        .query_row("SELECT case_id, status FROM wakes WHERE id = ?1", [wake], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })
        .optional()?;
    let Some((case, _)) = row.filter(|(_, status)| status == "queued") else {
        return Ok(());
    };
    match answer["option"].as_str() {
        Some("A") => {
            conn.execute(
                "UPDATE wakes SET on_fallback = 1, plan_hold = NULL WHERE id = ?1",
                [wake],
            )?;
            store::log(
                conn,
                now,
                "wake.on_fallback",
                json!({ "wake": wake_ref(wake), "case": case_ref(case) }),
            )?;
        }
        Some("C") => {
            crate::wakes::drop_wake(conn, wake, case, "dropped by the owner", now)?;
            crate::connection::working::given_up(conn, case, now)?;
            crate::talks::dropped(conn, wake, case, now)?;
        }
        _ => {}
    }
    Ok(())
}

/// Reads the plan every `every`, and soon after a wake ends, until the host stops. `url` is
/// [`usage::URL`] outside tests.
pub async fn serve(state: AppState, secrets: PathBuf, url: String, every: Duration) {
    let mut stopping = state.stopping();
    loop {
        let token = crate::runner::read_secrets(&secrets)
            .ok()
            .and_then(|all| all.into_iter().find(|(name, _)| name == TOKEN))
            .map(|(_, value)| value);
        let now = state.now();
        let read = match token {
            None => Err(format!("the host has no secret {TOKEN}")),
            Some(token) => usage::fetch(&url, token.trim(), now).await.map_err(|error| {
                crate::runs::redact(&format!("{error:#}"), std::slice::from_ref(&token))
            }),
        };
        if let Err(error) = state.db.write(move |tx| self::read(tx, read, now)).await {
            eprintln!("codescope-bots: keeping a reading of the plan: {error:#}");
        }
        tokio::select! {
            () = tokio::time::sleep(every) => {}
            () = state.plan_asked() => {}
            _ = stopping.changed() => return,
        }
    }
}

/// When the token in `secrets` was last written.
pub fn token_written(secrets: &Path) -> Option<Millis> {
    let modified = std::fs::metadata(secrets.join(TOKEN)).ok()?.modified().ok()?;
    let since = modified.duration_since(std::time::UNIX_EPOCH).ok()?;
    i64::try_from(since.as_millis()).ok()
}

/// A queued wake the plan holds back.
#[derive(Debug, Clone, PartialEq)]
pub struct Held {
    /// The wake.
    pub wake: i64,
    /// Its case.
    pub case: i64,
    /// Its bot.
    pub bot: String,
    /// Its priority.
    pub priority: Priority,
    /// Why: `no_reading`, `ceiling`, `plan_limit` or `signed_out`.
    pub why: String,
}

/// The queued wakes the plan holds back, oldest first.
pub fn held(conn: &Connection) -> Result<Vec<Held>> {
    Ok(queued(conn)?
        .into_iter()
        .filter_map(|w| {
            let why = w.hold?;
            Some(Held { wake: w.wake, case: w.case, bot: w.bot, priority: w.priority, why })
        })
        .collect())
}

/// Each bot's estimated share of the windows `reading` shows: what the windows rose by over its
/// wakes that started since each window began. Bots with no share are left out.
pub fn shares(conn: &Connection, reading: Option<&Reading>) -> Result<Vec<(String, f64, f64)>> {
    let began = |window: Option<usage::Window>, length: Millis| {
        window.and_then(|w| w.resets_at).map_or(Millis::MAX, |reset| reset - length)
    };
    let (five_began, week_began) = reading.map_or((Millis::MAX, Millis::MAX), |r| {
        (began(r.five_hour, 5 * HOUR), began(r.seven_day, 7 * DAY))
    });
    let mut stmt = conn.prepare(
        "SELECT bot,
                COALESCE(SUM(CASE WHEN started_at >= ?1 THEN plan_used END), 0),
                COALESCE(SUM(CASE WHEN started_at >= ?2 THEN week_used END), 0)
         FROM wakes WHERE plan_used IS NOT NULL OR week_used IS NOT NULL
         GROUP BY bot ORDER BY bot",
    )?;
    let rows = stmt.query_map(params![five_began, week_began], |row| {
        Ok((row.get(0)?, row.get(1)?, row.get(2)?))
    })?;
    let all = rows.collect::<rusqlite::Result<Vec<(String, f64, f64)>>>()?;
    Ok(all.into_iter().filter(|(_, five, week)| *five > 0.0 || *week > 0.0).collect())
}

#[cfg(test)]
mod tests;
