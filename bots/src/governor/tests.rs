use codescope_bots_proto::{Event, Priority};
use serde_json::{Value, json};

use super::*;
use crate::cases::Answer;
use crate::config::tests::write_repo;
use crate::store::{Store, log_after};
use crate::time::parse_rfc3339;
use crate::wakes::{self, Outcome, Started};

/// 2026-12-13T12:00:00Z.
const NOON: Millis = 1_797_163_200_000;

struct Host {
    store: Store,
    repo: Repo,
    _dir: tempfile::TempDir,
}

impl Host {
    /// Sentinel falls back on `claude-api`, on an API key; Concierge runs on `claude` alone.
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        write_repo(dir.path());
        let bot = dir.path().join("bots/concierge");
        std::fs::create_dir_all(&bot).unwrap();
        std::fs::write(
            bot.join("bot.json"),
            r#"{ "name": "Concierge", "purpose": "Support.", "backend": { "agent": "claude" } }"#,
        )
        .unwrap();
        std::fs::write(
            bot.join("watches.json"),
            r#"[{ "id": "any", "on": { "connector": "kuma" }, "priority": "background",
                  "prompt": "p" }]"#,
        )
        .unwrap();
        let repo = Repo::load(dir.path()).unwrap();
        Host { store: Store::in_memory().unwrap(), repo, _dir: dir }
    }

    fn with<T>(&mut self, change: impl FnOnce(&Connection, &Repo) -> Result<T>) -> T {
        let tx = self.store.begin().unwrap();
        let done = change(&tx, &self.repo).unwrap();
        tx.commit().unwrap();
        done
    }

    /// A monitor going down: an urgent wake for Sentinel, a background one for Concierge.
    fn down(&mut self, id: &str, now: Millis) {
        let event = Event {
            id: id.into(),
            connector: "kuma".into(),
            kind: "monitor.down".into(),
            subject: "kuma:monitor/12".into(),
            actor: None,
            to: None,
            occurred_at: "2026-12-13T12:00:00Z".into(),
            title: "monitor 12 down".into(),
            body: String::new(),
            data: Value::Null,
        };
        self.with(|tx, repo| crate::router::route(tx, repo, &event, None, now));
    }

    fn start(&mut self, now: Millis) -> Option<Started> {
        self.with(|tx, repo| {
            tend(tx, repo, None, now)?;
            wakes::start_next(tx, repo, &|_| true, now)
        })
    }

    fn reading(&mut self, five: f64, week: f64, now: Millis) {
        let reset = Some(now + 2 * HOUR);
        let reading = Reading {
            five_hour: Some(usage::Window { percent: five, resets_at: reset }),
            seven_day: Some(usage::Window { percent: week, resets_at: Some(now + 3 * DAY) }),
            at: now,
        };
        self.with(|tx, _| read(tx, Ok(reading), now));
    }

    fn query<T: rusqlite::types::FromSql>(&self, sql: &str) -> Vec<T> {
        let conn = self.store.conn();
        let mut stmt = conn.prepare(sql).unwrap();
        let rows = stmt.query_map([], |row| row.get(0)).unwrap();
        rows.collect::<rusqlite::Result<_>>().unwrap()
    }

    fn open_asks(&self) -> Vec<(i64, String, String)> {
        let conn = self.store.conn();
        let mut stmt = conn
            .prepare("SELECT id, purpose, question FROM asks WHERE status = 'open' ORDER BY id")
            .unwrap();
        let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?))).unwrap();
        rows.collect::<rusqlite::Result<_>>().unwrap()
    }

    fn answer(&mut self, ask: i64, option: &str, now: Millis) {
        let answer = Answer::Option(option.into());
        self.with(|tx, _| cases::answer_ask(tx, ask, &answer, "owner", now));
    }

    fn logged(&self, kind: &str) -> Vec<Value> {
        let entries = log_after(self.store.conn(), 0, 10_000).unwrap();
        entries.into_iter().filter(|e| e.kind == kind).map(|e| e.data).collect()
    }
}

fn reading_at(five: f64, week: f64, at: Millis) -> State {
    let window = |percent| Some(usage::Window { percent, resets_at: None });
    State {
        reading: Some(Reading { five_hour: window(five), seven_day: window(week), at }),
        ..State::default()
    }
}

#[test]
fn each_priority_starts_below_its_ceilings_and_urgent_always() {
    let hold = |five, week, priority| reading_at(five, week, NOON).hold(priority, NOON);
    assert_eq!(hold(59.0, 69.0, Priority::Background), None);
    let at_60 = hold(60.0, 10.0, Priority::Background).unwrap();
    assert_eq!(at_60, Hold::Ceiling { window: "5-hour window", percent: 60.0, ceiling: 60.0 });
    assert_eq!(hold(10.0, 70.0, Priority::Background).unwrap().key(), "ceiling");
    assert_eq!(hold(84.0, 89.0, Priority::Normal), None);
    assert_eq!(hold(85.0, 10.0, Priority::Normal).unwrap().key(), "ceiling");
    assert_eq!(hold(10.0, 90.0, Priority::Normal).unwrap().key(), "ceiling");
    assert_eq!(hold(99.0, 99.0, Priority::Urgent), None);
    let text = at_60.text(Priority::Background, NOON);
    let said = "background work waits for the plan's 5-hour window to be below 60 %; it is at 60 %";
    assert_eq!(text, said);
}

#[test]
fn without_a_fresh_reading_background_work_waits_and_the_rest_runs() {
    let none = State::default();
    assert_eq!(none.hold(Priority::Background, NOON), Some(Hold::NoReading));
    assert_eq!(none.hold(Priority::Normal, NOON), None);
    assert_eq!(none.hold(Priority::Urgent, NOON), None);
    let stale = reading_at(10.0, 10.0, NOON - FRESH);
    assert_eq!(stale.hold(Priority::Background, NOON), Some(Hold::NoReading));
    assert_eq!(stale.hold(Priority::Normal, NOON), None, "a stale 10 % holds nothing back");
    let fresh = reading_at(10.0, 10.0, NOON - FRESH + 1);
    assert_eq!(fresh.hold(Priority::Background, NOON), None);
}

#[test]
fn an_owner_may_let_background_work_run_without_a_reading_until_a_wake_hears_a_warning() {
    let none = State::default();
    assert_eq!(none.hold_with(Priority::Background, true, NOON), None);
    assert_eq!(none.hold_with(Priority::Background, false, NOON), Some(Hold::NoReading));
    let five_only = State {
        reading: Some(Reading {
            five_hour: Some(usage::Window { percent: 10.0, resets_at: None }),
            seven_day: None,
            at: NOON,
        }),
        ..State::default()
    };
    assert_eq!(five_only.hold_with(Priority::Background, true, NOON), None);

    let store = Store::in_memory().unwrap();
    let conn = store.conn();
    heard(conn, "allowed_warning", Some(NOON + 2 * HOUR), NOON).unwrap();
    let warned = load(conn).unwrap();
    let until = NOON + 2 * HOUR;
    assert_eq!(warned.hold_with(Priority::Background, true, NOON), Some(Hold::Warned { until }));
    assert_eq!(warned.hold_with(Priority::Normal, true, NOON), None);
    assert_eq!(warned.hold_with(Priority::Background, true, until), None, "it ends at the reset");
    let text = Hold::Warned { until }.text(Priority::Background, NOON);
    let said = "background work waits: a wake heard the plan is near a limit, until 14:00 UTC";
    assert_eq!(text, said);
    assert_eq!(Hold::Warned { until }.key(), "warned");

    let fresh = State { warned_until: Some(until), ..reading_at(10.0, 10.0, NOON) };
    assert_eq!(fresh.hold_with(Priority::Background, true, NOON), None, "a reading decides");
    heard(conn, "allowed", None, NOON + MINUTE).unwrap();
    assert_eq!(load(conn).unwrap().warned_until, None, "the plan is fine again");
    heard(conn, "allowed_warning", None, NOON).unwrap();
    let unnamed = load(conn).unwrap().warned_until;
    assert_eq!(unnamed, Some(NOON + LIMIT_UNKNOWN), "no reset named: an hour");
}

#[test]
fn a_wake_that_hears_its_plan_refused_waits_for_the_reset_it_names() {
    let store = Store::in_memory().unwrap();
    let conn = store.conn();
    heard(conn, "rejected", Some(NOON + 3 * HOUR), NOON).unwrap();
    stopped(conn, Stopped::Limit, NOON + MINUTE).unwrap();
    assert_eq!(load(conn).unwrap().limit_until, Some(NOON + 3 * HOUR));
    let other = Store::in_memory().unwrap();
    stopped(other.conn(), Stopped::Limit, NOON).unwrap();
    assert_eq!(load(other.conn()).unwrap().limit_until, Some(NOON + LIMIT_UNKNOWN));
}

#[test]
fn a_plan_limit_or_a_sign_out_holds_every_priority() {
    let limited = State { limit_until: Some(NOON + HOUR), ..reading_at(10.0, 10.0, NOON) };
    for priority in [Priority::Background, Priority::Normal, Priority::Urgent] {
        assert_eq!(limited.hold(priority, NOON), Some(Hold::PlanLimit { until: NOON + HOUR }));
    }
    assert_eq!(limited.hold(Priority::Urgent, NOON + HOUR), None, "the limit ends on time");
    let out = State { signed_out: Some(NOON), ..State::default() };
    assert_eq!(out.hold(Priority::Urgent, NOON), Some(Hold::SignedOut));
    let until = NOON + 2 * HOUR + 20 * MINUTE;
    let text = Hold::PlanLimit { until }.text(Priority::Urgent, NOON);
    assert_eq!(text, "waiting for the plan to reset at 14:20 UTC");
    assert_eq!(clock(NOON + DAY, NOON), "2026-12-14 12:00 UTC");
}

#[test]
fn only_a_backend_on_an_api_key_escapes_the_plan() {
    let host = Host::new();
    assert!(governs(&host.repo, "claude"));
    assert!(!governs(&host.repo, "claude-api"));
    assert!(governs(&host.repo, "codex"), "a backend host.json does not name is the plan's");
    let sentinel = &host.repo.bots["sentinel"];
    assert_eq!(backend_of(sentinel, false), Some("claude"));
    assert_eq!(backend_of(sentinel, true), Some("claude-api"));
    assert_eq!(backend_of(&host.repo.bots["concierge"], true), None);
}

#[test]
fn the_scheduler_leaves_what_the_plan_holds_and_the_case_says_why_once() {
    let mut host = Host::new();
    host.reading(65.0, 20.0, NOON);
    host.down("e1", NOON);
    let started = host.start(NOON + 1).unwrap();
    assert_eq!(started.bot, "sentinel", "urgent runs past every ceiling");
    assert!(host.start(NOON + 2).is_none(), "background waits above 60 %");
    assert!(host.start(NOON + 3).is_none());
    let holds: Vec<String> =
        host.query("SELECT plan_hold FROM wakes WHERE bot = 'concierge' AND status = 'queued'");
    assert_eq!(holds, ["ceiling"]);
    let said: Vec<String> = host.query("SELECT data FROM timeline WHERE kind = 'governor'");
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(said[0].contains("background work waits for the plan's 5-hour window"), "{said:?}");
    host.reading(40.0, 20.0, NOON + MINUTE);
    assert_eq!(host.start(NOON + MINUTE + 1).unwrap().bot, "concierge");
}

#[test]
fn a_wake_the_plan_stops_waits_for_the_reset_without_counting_as_a_failure() {
    let mut host = Host::new();
    host.reading(97.0, 50.0, NOON);
    host.down("e1", NOON);
    let started = host.start(NOON + 1).unwrap();
    assert_eq!(started.priority, Priority::Urgent);
    host.with(|tx, _| stopped(tx, Stopped::Limit, NOON + 2));
    let waits = Outcome::Waits("a plan limit".into());
    host.with(|tx, _| wakes::finish(tx, started.wake, &waits, NOON + 2));
    let (status, failures): (String, i64) = host
        .store
        .conn()
        .query_row("SELECT status, failures FROM wakes WHERE id = ?1", [started.wake], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .unwrap();
    assert_eq!((status.as_str(), failures), ("queued", 0));
    assert_eq!(load(host.store.conn()).unwrap().limit_until, Some(NOON + 2 * HOUR));
    assert!(host.start(NOON + 3).is_none(), "urgent work waits at a plan limit too");
    let asks = host.open_asks();
    assert_eq!(asks.len(), 1, "{asks:?}");
    assert_eq!(asks[0].1, "plan_wait");
    let asked = "Sentinel cannot run until 14:00 UTC (plan limit), and this case is urgent.";
    assert_eq!(asks[0].2, asked);
    let options: Vec<String> = host.query("SELECT options FROM asks WHERE purpose = 'plan_wait'");
    assert!(options[0].contains("Run it on claude-api now"), "{options:?}");
    assert!(host.start(NOON + 4).is_none());
    assert_eq!(host.open_asks().len(), 1, "one ask per wake");
    assert!(host.logged("usage.limit").len() == 1);
    assert!(host.start(NOON + 2 * HOUR).is_some(), "the reset ends the limit");
    assert!(host.open_asks().is_empty(), "the ask whose wake runs again is withdrawn");
}

#[test]
fn the_owner_runs_an_urgent_wake_on_the_fallback_or_drops_it() {
    let mut host = Host::new();
    host.down("e1", NOON);
    let started = host.start(NOON + 1).unwrap();
    host.with(|tx, _| stopped(tx, Stopped::Limit, NOON + 2));
    host.with(|tx, _| wakes::finish(tx, started.wake, &Outcome::Waits("limit".into()), NOON + 2));
    assert_eq!(load(host.store.conn()).unwrap().limit_until, Some(NOON + 2 + LIMIT_UNKNOWN));
    assert!(host.start(NOON + 3).is_none());
    let ask = host.open_asks()[0].0;
    host.answer(ask, "A", NOON + 4);
    let again = host.start(NOON + 5).unwrap();
    assert_eq!(again.wake, started.wake);
    assert!(again.on_fallback, "it runs on claude-api");
    assert_eq!(host.logged("wake.on_fallback").len(), 1);

    let mut host = Host::new();
    host.down("e1", NOON);
    let started = host.start(NOON + 1).unwrap();
    host.with(|tx, _| stopped(tx, Stopped::Limit, NOON + 2));
    host.with(|tx, _| wakes::finish(tx, started.wake, &Outcome::Waits("limit".into()), NOON + 2));
    host.start(NOON + 3);
    host.answer(host.open_asks()[0].0, "C", NOON + 4);
    let status: Vec<String> = host.query("SELECT status FROM wakes WHERE bot = 'sentinel'");
    assert_eq!(status, ["dropped"]);
    host.start(NOON + 5);
    assert!(host.open_asks().is_empty(), "a dropped wake is asked about no more");
}

#[test]
fn a_bot_with_no_fallback_on_a_key_is_offered_only_to_wait_or_look() {
    let mut host = Host::new();
    host.with(|tx, _| stopped(tx, Stopped::Limit, NOON));
    host.down("e1", NOON);
    host.with(|tx, _| Ok(tx.execute("UPDATE wakes SET priority = 'urgent'", [])?));
    host.start(NOON + 1);
    let options: Vec<String> =
        host.query("SELECT options FROM asks WHERE question LIKE 'Concierge cannot run%'");
    assert_eq!(options.len(), 1, "{options:?}");
    let keys: Vec<String> = serde_json::from_str::<Vec<Value>>(&options[0])
        .unwrap()
        .iter()
        .map(|o| o["key"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(keys, ["B", "C"]);
}

#[test]
fn signed_out_holds_every_wake_and_asks_on_the_host_case_until_a_new_token() {
    let mut host = Host::new();
    host.with(|tx, _| stopped(tx, Stopped::SignedOut, NOON));
    host.with(|tx, _| stopped(tx, Stopped::SignedOut, NOON + 1));
    assert_eq!(host.logged("usage.signed_out").len(), 1);
    host.down("e1", NOON + 2);
    assert!(host.start(NOON + 3).is_none());
    let asks = host.open_asks();
    let purposes: Vec<&str> = asks.iter().map(|(_, p, _)| p.as_str()).collect();
    assert_eq!(purposes, ["signed_out", "plan_wait"], "{asks:?}");
    assert!(asks[0].2.contains("claude setup-token"), "{asks:?}");
    host.start(NOON + 4);
    assert_eq!(host.open_asks().len(), 2, "no second ask");
    let started = host.with(|tx, repo| {
        tend(tx, repo, Some(NOON - 1), NOON + 5)?;
        wakes::start_next(tx, repo, &|_| true, NOON + 5)
    });
    assert!(started.is_none(), "a token older than the sign-out is the one that failed");
    let started = host.with(|tx, repo| {
        tend(tx, repo, Some(NOON + 6), NOON + 7)?;
        wakes::start_next(tx, repo, &|_| true, NOON + 7)
    });
    assert_eq!(started.unwrap().bot, "sentinel");
    assert!(host.open_asks().is_empty(), "{:?}", host.open_asks());
    assert_eq!(host.logged("usage.signed_in").len(), 1);
}

#[test]
fn the_owner_says_the_new_token_is_in() {
    let mut host = Host::new();
    host.with(|tx, _| stopped(tx, Stopped::SignedOut, NOON));
    host.start(NOON + 1);
    let ask = host.open_asks()[0].0;
    host.answer(ask, "A", NOON + 2);
    host.down("e1", NOON + 3);
    assert_eq!(host.start(NOON + 4).unwrap().bot, "sentinel");
    assert_eq!(load(host.store.conn()).unwrap().signed_out, None);
}

#[test]
fn a_reading_moves_the_limit_and_gives_each_wake_its_share() {
    let mut host = Host::new();
    host.reading(30.0, 40.0, NOON);
    host.down("e1", NOON);
    let urgent = host.start(NOON + 1).unwrap();
    host.with(|tx, _| wakes::finish(tx, urgent.wake, &Outcome::Done, NOON + MINUTE));
    host.reading(34.5, 41.0, NOON + 2 * MINUTE);
    let used: Vec<f64> = host.query("SELECT plan_used FROM wakes WHERE bot = 'sentinel'");
    assert_eq!(used, [4.5]);
    let shares = shares(host.store.conn(), load(host.store.conn()).unwrap().reading.as_ref());
    assert_eq!(shares.unwrap(), [("sentinel".to_string(), 4.5, 1.0)]);

    host.reading(100.0, 41.0, NOON + 3 * MINUTE);
    let state = load(host.store.conn()).unwrap();
    let reset = Some(NOON + 3 * MINUTE + 2 * HOUR);
    assert_eq!(state.limit_until, reset, "a used-up window is a limit");
    host.reading(3.0, 41.0, NOON + 4 * MINUTE);
    let state = load(host.store.conn()).unwrap();
    assert_eq!(state.limit_until, None, "a reading past the reset ends it");
    let updates = host.logged("usage.updated");
    host.reading(3.4, 41.2, NOON + 5 * MINUTE);
    assert_eq!(host.logged("usage.updated").len(), updates.len(), "less than a percent is quiet");
    host.with(|tx, _| read(tx, Err("401".into()), NOON + 6 * MINUTE));
    let last = host.logged("usage.updated").pop().unwrap();
    assert_eq!(last["unread"], json!("401"));
    assert_eq!(last["five_hour"]["percent"], json!(3.4));
    let at = parse_rfc3339(last["read_at"].as_str().unwrap()).unwrap();
    assert_eq!(at, NOON + 5 * MINUTE);
}

#[test]
fn a_reading_taken_before_a_wake_hit_the_limit_does_not_end_it() {
    let mut host = Host::new();
    host.with(|tx, _| stopped(tx, Stopped::Limit, NOON + MINUTE));
    let until = load(host.store.conn()).unwrap().limit_until;
    assert_eq!(until, Some(NOON + MINUTE + LIMIT_UNKNOWN));
    let window = |percent| Some(usage::Window { percent, resets_at: None });
    let before = Reading { five_hour: window(80.0), seven_day: window(50.0), at: NOON };
    host.with(|tx, _| read(tx, Ok(before), NOON + 2 * MINUTE));
    let state = load(host.store.conn()).unwrap();
    assert_eq!(state.limit_until, until, "the reading was asked for before the limit showed");
    let after = Reading { at: NOON + 3 * MINUTE, ..before };
    host.with(|tx, _| read(tx, Ok(after), NOON + 3 * MINUTE));
    assert_eq!(load(host.store.conn()).unwrap().limit_until, None, "a later one ends it");
}

#[test]
fn a_reading_without_a_window_is_no_reading_for_background_work() {
    assert_eq!(usage::parse("{}", NOON), None, "no window at all is no reading");
    let week_only = State {
        reading: Some(Reading {
            five_hour: None,
            seven_day: Some(usage::Window { percent: 10.0, resets_at: None }),
            at: NOON,
        }),
        ..State::default()
    };
    assert_eq!(week_only.hold(Priority::Background, NOON), Some(Hold::NoReading));
    assert_eq!(week_only.hold(Priority::Normal, NOON), None);
}

#[test]
fn the_held_list_names_each_wake_and_why() {
    let mut host = Host::new();
    host.down("e1", NOON);
    host.start(NOON + 1);
    let held = held(host.store.conn()).unwrap();
    assert_eq!(held.len(), 1);
    assert_eq!((held[0].bot.as_str(), held[0].why.as_str()), ("concierge", "no_reading"));
}
