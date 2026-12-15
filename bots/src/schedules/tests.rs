use rusqlite::Connection;

use super::*;
use crate::config::tests::write_repo;
use crate::git::tests::commit_all;
use crate::router::How;
use crate::store::{Store, log_after};
use crate::time::{DAY, MINUTE, rfc3339};

/// 2026-12-13T12:00:00Z.
const NOON: Millis = 1_797_163_200_000;

const WATCHES: &str = r#"[
  { "id": "six-hourly", "schedule": { "cron": "0 */6 * * *", "tz": "UTC" },
    "priority": "background", "prompt": "Look around." },
  { "id": "tight", "schedule": { "cron": "0 */6 * * *", "tz": "UTC", "grace": "1h" },
    "prompt": "Only on time." },
  { "id": "probed", "schedule": { "cron": "0 13 * * *", "tz": "UTC" },
    "precheck": { "kind": "command", "path": "checks/health.sh", "expect": "fail" },
    "prompt": "Something is not green." }
]"#;

struct Host {
    store: Store,
    repo: Repo,
    git: Git,
    _dir: tempfile::TempDir,
}

impl Host {
    /// Herald, with three schedules, in a clone of one commit.
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        write_repo(dir.path());
        let bot = dir.path().join("bots/herald");
        std::fs::create_dir_all(&bot).unwrap();
        std::fs::write(
            bot.join("bot.json"),
            r#"{ "name": "Herald", "purpose": "Briefings.", "backend": { "agent": "claude" } }"#,
        )
        .unwrap();
        std::fs::write(bot.join("watches.json"), WATCHES).unwrap();
        let checks = dir.path().join("checks");
        std::fs::create_dir_all(&checks).unwrap();
        std::fs::write(checks.join("health.sh"), "#!/bin/sh\necho disk at 97%\nexit 3\n").unwrap();
        let git = commit_all(dir.path());
        let repo = Repo::at(&git, &git.head().unwrap()).unwrap();
        Host { store: Store::in_memory().unwrap(), repo, git, _dir: dir }
    }

    fn with<T>(&mut self, change: impl FnOnce(&Connection, &Repo) -> Result<T>) -> T {
        let tx = self.store.begin().unwrap();
        let done = change(&tx, &self.repo).unwrap();
        tx.commit().unwrap();
        done
    }

    fn due(&mut self, now: Millis) -> Vec<(String, String)> {
        let due = self.with(|tx, repo| due(tx, repo, now));
        due.into_iter().map(|d| (d.watch, rfc3339(d.at))).collect()
    }

    fn fire(&mut self, watch: &str, at: Millis, probe: Probe, now: Millis) -> Fired {
        let found = self.repo.bots["herald"].watches.iter().find(|w| w.id == watch);
        let reads = found.map(|w| serde_json::to_string(w).unwrap()).unwrap_or_default();
        let due = Due { bot: "herald".into(), watch: watch.into(), at, reads };
        self.with(|tx, repo| fired(tx, repo, &due, &probe, now))
    }

    fn logged(&self, kind: &str) -> Vec<Value> {
        log_after(self.store.conn(), 0, 100)
            .unwrap()
            .into_iter()
            .filter(|entry| entry.kind == kind)
            .map(|entry| entry.data)
            .collect()
    }

    fn watch(&mut self, id: &str) -> &mut Watch {
        let bot = self.repo.bots.get_mut("herald").unwrap();
        bot.watches.iter_mut().find(|w| w.id == id).unwrap()
    }
}

#[test]
fn a_schedule_starts_from_now_and_its_due_time_wakes_the_bot_once() {
    let mut host = Host::new();
    assert!(host.due(NOON).is_empty(), "a schedule seen for the first time runs no past time");
    let at = NOON + 6 * HOUR;
    let due = host.due(at + MINUTE);
    assert!(due.contains(&("six-hourly".into(), "2026-12-13T18:00:00Z".into())), "{due:?}");
    let Fired::Woke(delivery) = host.fire("six-hourly", at, Probe::None, at + MINUTE) else {
        panic!("the schedule woke no one");
    };
    assert_eq!(delivery.how, How::Opened);
    assert!(delivery.wake.is_some());
    let case = delivery.case.unwrap();
    let (kind, subject, occurred, body): (String, String, String, String) = host
        .store
        .conn()
        .query_row(
            "SELECT e.kind, e.subject, e.occurred_at, e.body FROM events e
             JOIN case_events c ON c.event_id = e.id WHERE c.case_id = ?1 AND c.watch = ?2",
            params![case, "six-hourly"],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .unwrap();
    assert_eq!(kind, "schedule");
    assert_eq!(subject, "host:schedule/herald/six-hourly");
    assert_eq!(occurred, "2026-12-13T18:00:00Z");
    assert_eq!(body, "It has no precheck.");
    assert_eq!(host.fire("six-hourly", at, Probe::None, at + MINUTE), Fired::Gone, "once only");
    let due = host.due(at + 2 * MINUTE);
    assert!(!due.iter().any(|(w, _)| w == "six-hourly"), "{due:?}");
    assert_eq!(host.logged("schedule.fired").len(), 1);
}

#[test]
fn a_schedule_missed_while_the_host_was_down_runs_its_latest_time_within_its_grace_only() {
    let mut host = Host::new();
    host.due(NOON);
    // Down from noon to 08:00 the next morning: 18:00, 00:00 and 06:00 went by.
    let back = NOON + 20 * HOUR;
    let due = host.due(back);
    assert!(due.contains(&("six-hourly".into(), "2026-12-14T06:00:00Z".into())), "{due:?}");
    assert_eq!(due.iter().filter(|(w, _)| w == "six-hourly").count(), 1, "the latest only");
    assert!(!due.iter().any(|(w, _)| w == "tight"), "two hours late is past an hour's grace");
    let missed = host.logged("schedule.missed");
    let missed: Vec<&Value> = missed.iter().filter(|m| m["watch"] != "probed").collect();
    assert_eq!(missed.len(), 1, "{missed:?}");
    assert_eq!(missed[0]["watch"], "tight");
    assert!(!host.due(back + MINUTE).iter().any(|(w, _)| w == "tight"), "a miss is settled");
    let next = host.due(NOON + DAY + 6 * HOUR);
    assert!(next.contains(&("tight".into(), "2026-12-14T18:00:00Z".into())), "{next:?}");
}

#[test]
fn a_precheck_that_finds_nothing_wrong_costs_no_wake_and_one_that_cannot_run_wakes_anyway() {
    let mut host = Host::new();
    host.due(NOON);
    let at = NOON + HOUR;
    let ok = Probe::Ok("checks/health.sh exits 0".into());
    assert_eq!(host.fire("probed", at, ok, at), Fired::Skipped);
    let skipped = host.logged("schedule.skipped");
    assert_eq!(skipped[0]["precheck"]["result"], "ok");
    let cases: i64 = host
        .store
        .conn()
        .query_row("SELECT count(*) FROM cases WHERE bot = 'herald'", [], |row| row.get(0))
        .unwrap();
    assert_eq!(cases, 0);
    let next = at + DAY;
    let broken = Probe::Broken("checks/health.sh: no such file".into());
    let Fired::Woke(delivery) = host.fire("probed", next, broken, next) else {
        panic!("a broken precheck woke no one");
    };
    let body: String = host
        .store
        .conn()
        .query_row(
            "SELECT e.body FROM events e JOIN case_events c ON c.event_id = e.id
             WHERE c.case_id = ?1",
            [delivery.case.unwrap()],
            |row| row.get(0),
        )
        .unwrap();
    assert!(body.contains("could not run (checks/health.sh: no such file)"), "{body}");
    let entry: String = host
        .store
        .conn()
        .query_row(
            "SELECT data FROM timeline WHERE case_id = ?1 AND kind = 'event'",
            [delivery.case.unwrap()],
            |row| row.get(0),
        )
        .unwrap();
    let entry: Value = serde_json::from_str(&entry).unwrap();
    assert_eq!(entry["body"], body, "the timeline says what the precheck found");
    assert!(Probe::Fail("x".into()).wakes(Some(Expect::Fail)));
    assert!(!Probe::Fail("x".into()).wakes(Some(Expect::Ok)));
    assert!(Probe::Ok("x".into()).wakes(Some(Expect::Ok)));
}

#[test]
fn a_paused_watch_never_comes_due_and_starts_from_now_when_it_resumes() {
    let mut host = Host::new();
    host.due(NOON);
    host.watch("six-hourly").paused = true;
    assert!(!host.due(NOON + 7 * HOUR).iter().any(|(w, _)| w == "six-hourly"));
    host.watch("six-hourly").paused = false;
    let back = NOON + 8 * HOUR;
    assert!(!host.due(back).iter().any(|(w, _)| w == "six-hourly"), "18:00 was not saved up");
    let due = host.due(NOON + DAY);
    assert!(due.contains(&("six-hourly".into(), "2026-12-14T12:00:00Z".into())), "{due:?}");
    let event = codescope_bots_proto::Event {
        id: "1".into(),
        connector: "kuma".into(),
        kind: "monitor.down".into(),
        subject: "kuma:monitor/1".into(),
        actor: None,
        to: None,
        occurred_at: String::new(),
        title: "down".into(),
        body: String::new(),
        data: Value::Null,
    };
    let sentinel = host.repo.bots.get_mut("sentinel").unwrap();
    for watch in &mut sentinel.watches {
        watch.paused = true;
    }
    let routed = host.with(|tx, repo| router::route(tx, repo, &event, None, NOON));
    assert!(matches!(routed, router::Routed::Unmatched { .. }), "a paused watch matches nothing");
}

#[test]
fn a_watch_that_changed_while_its_precheck_ran_does_not_fire() {
    let mut host = Host::new();
    host.due(NOON);
    let at = NOON + 6 * HOUR;
    host.due(at);
    host.watch("six-hourly").paused = true;
    assert_eq!(host.fire("six-hourly", at, Probe::None, at), Fired::Gone);
}

#[test]
fn a_precheck_result_is_not_judged_by_an_expectation_that_changed_while_it_ran() {
    let mut host = Host::new();
    host.due(NOON);
    let at = NOON + HOUR;
    let due = host.with(|tx, repo| due(tx, repo, at));
    let due = due.into_iter().find(|d| d.watch == "probed").unwrap();
    if let Some(Precheck::Command { expect, .. }) = &mut host.watch("probed").precheck {
        *expect = Expect::Ok;
    }
    let ok = Probe::Ok("checks/health.sh exits 0".into());
    let settled = host.with(|tx, repo| fired(tx, repo, &due, &ok, at));
    assert_eq!(settled, Fired::Gone, "the result answered the old expectation");
    let again = host.due(at + MINUTE);
    assert!(again.contains(&("probed".into(), "2026-12-13T13:00:00Z".into())), "{again:?}");
}

#[cfg(unix)]
#[tokio::test]
async fn a_command_precheck_runs_the_script_from_the_bots_repo_at_its_commit() {
    let host = Host::new();
    let commit = host.repo.commit.clone();
    let probe = command(&host.git, commit.as_deref(), "checks/health.sh").await;
    assert_eq!(probe, Probe::Fail("checks/health.sh exits 3, saying: disk at 97%".into()));
    let missing = command(&host.git, commit.as_deref(), "checks/none.sh").await;
    assert!(matches!(&missing, Probe::Broken(why) if why.contains("not in the bots repo")));
}

#[tokio::test]
async fn a_tcp_precheck_says_whether_the_port_takes_a_connection() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let open = listener.local_addr().unwrap().to_string();
    let host = Host::new();
    let tcp = |address: &str| Precheck::Tcp { address: address.into(), expect: Expect::Fail };
    let probe = probe(&tcp(&open), &client(), &host.git, None).await;
    assert!(matches!(&probe, Probe::Ok(said) if said.contains("accepts")), "{probe:?}");
    // Bound and not listening: it refuses, and no test next to this one gets the port.
    let held = tokio::net::TcpSocket::new_v4().unwrap();
    held.bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let shut = held.local_addr().unwrap().to_string();
    let closed = super::probe(&tcp(&shut), &client(), &host.git, None).await;
    assert!(matches!(closed, Probe::Fail(_)), "{closed:?}");
}
