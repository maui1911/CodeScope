use super::*;

use crate::kuma::Monitor;
use crate::runs::{self, Ran};
use crate::store::Store;
use crate::tools::tests::case_and_wake;

/// The events the host handed to a bot, each in a wake: a queued one or a new one.
const TO_BOT: &str = "SELECT COUNT(*) FROM case_events";

fn count(conn: &Connection, sql: &str) -> i64 {
    conn.query_row(sql, [], |row| row.get(0)).unwrap()
}

/// One reading a minute after the run, then three more three minutes apart.
fn spec() -> Verify {
    Verify {
        probe: "kuma.monitor.status".into(),
        of: "case.subject".into(),
        first_after: 60_000,
        then: 3,
        every: 180_000,
    }
}

/// A case on `kuma:monitor/12`, a run on it that ended `done` at 10 000, and its verify.
fn ran(conn: &Connection) -> (i64, i64) {
    let (case, _) = case_and_wake(conn);
    let body = json!({ "action": "docker.restart", "argv": ["docker", "restart", "api"],
                       "host": "web-1", "commits": { "bots": "c1" } });
    let run = runs::queue(conn, case, "sentinel", None, None, &body, "ssh-exec", false, 2_000)
        .unwrap();
    runs::take(conn, Some("c1"), 3_000).unwrap();
    let done = Ran {
        exit_code: Some(0),
        ..Ran::default()
    };
    runs::finish(conn, run, &done, 10_000).unwrap();
    let verify = schedule(conn, run, &spec(), 10_000).unwrap().unwrap();
    (case, verify)
}

fn status(conn: &Connection, verify: i64) -> String {
    conn.query_row("SELECT status FROM verifies WHERE id = ?1", [verify], |r| r.get(0)).unwrap()
}

fn case_status(conn: &Connection, case: i64) -> CaseStatus {
    cases::get(conn, case).unwrap().unwrap().status
}

#[test]
fn readings_come_when_the_action_says_and_all_up_holds() {
    let store = Store::in_memory().unwrap();
    let conn = store.conn();
    let (case, verify) = ran(conn);
    assert_eq!(due(conn, 69_999).unwrap(), [], "the first reading is a minute after");
    let first = due(conn, 70_000).unwrap();
    assert_eq!(first[0].subject, "kuma:monitor/12");
    assert_eq!(evidence(conn, case).unwrap(), Evidence::Waiting(verify, 70_000 + 3 * 180_000));

    let wakes = count(conn, TO_BOT);
    for (n, at) in [70_000, 250_000, 430_000].into_iter().enumerate() {
        record(conn, verify, &Reading::Up, at).unwrap();
        assert_eq!(status(conn, verify), "waiting", "reading {}", n + 1);
        assert_eq!(due(conn, at + 179_999).unwrap(), [], "the next is three minutes on");
    }
    record(conn, verify, &Reading::Up, 610_000).unwrap();
    assert_eq!(status(conn, verify), "held");
    assert_eq!(evidence(conn, case).unwrap(), Evidence::Held(verify));
    assert_eq!(count(conn, TO_BOT), wakes + 1, "the bot hears it held");
    assert_ne!(case_status(conn, case), CaseStatus::Resolved, "the bot decides; nothing closed");

    // The monitor went down again since: the readings no longer say it is well.
    conn.execute(
        "INSERT INTO events (connector, external_id, kind, subject, origin, occurred_at,
                             received_at, title, body, data)
         VALUES ('kuma', 'k9', 'monitor.down', 'kuma:monitor/12', 'machine', '', 700000, '', '',
                 '{}')",
        [],
    )
    .unwrap();
    assert_eq!(evidence(conn, case).unwrap(), Evidence::None);
}

#[test]
fn a_reading_of_down_fails_at_once_and_wakes_the_bot() {
    let store = Store::in_memory().unwrap();
    let conn = store.conn();
    let (case, verify) = ran(conn);
    let wakes = count(conn, TO_BOT);
    record(conn, verify, &Reading::Up, 70_000).unwrap();
    record(conn, verify, &Reading::Down, 250_000).unwrap();
    assert_eq!(status(conn, verify), "failed");
    assert_eq!(due(conn, 10_000_000).unwrap(), [], "no more readings");
    assert_eq!(count(conn, TO_BOT), wakes + 1, "a fix that did not hold wakes the bot");
    let kind: String = conn
        .query_row("SELECT kind FROM events ORDER BY id DESC LIMIT 1", [], |row| row.get(0))
        .unwrap();
    assert_eq!(kind, "verify.failed");
    assert_eq!(evidence(conn, case).unwrap(), Evidence::None);
}

#[test]
fn a_reading_that_could_not_be_taken_leaves_it_unverified_not_held() {
    let store = Store::in_memory().unwrap();
    let conn = store.conn();
    let (case, verify) = ran(conn);
    resolve_when_held(conn, verify).unwrap();
    for reading in [
        Reading::Up,
        Reading::Unreadable("kuma.lan answers 502".into()),
        Reading::Up,
        Reading::Up,
    ] {
        record(conn, verify, &reading, 70_000).unwrap();
    }
    assert_eq!(status(conn, verify), "unverified");
    assert_ne!(case_status(conn, case), CaseStatus::Resolved, "it was asked, but not shown");
    let entries: Vec<String> = {
        let mut stmt = conn
            .prepare("SELECT data FROM timeline WHERE case_id = ?1 AND kind = 'verify' ORDER BY id")
            .unwrap();
        stmt.query_map([case], |row| row.get(0)).unwrap().map(Result::unwrap).collect()
    };
    assert!(entries[2].contains("kuma.lan answers 502"), "{}", entries[2]);
}

#[test]
fn readings_that_hold_close_the_case_its_bot_asked_to_close_and_a_closed_case_stops_them() {
    let store = Store::in_memory().unwrap();
    let conn = store.conn();
    let (case, verify) = ran(conn);
    resolve_when_held(conn, verify).unwrap();
    let wakes = count(conn, TO_BOT);
    for _ in 0..4 {
        record(conn, verify, &Reading::Up, 70_000).unwrap();
    }
    assert_eq!(case_status(conn, case), CaseStatus::Resolved);
    assert!(count(conn, TO_BOT) <= wakes, "closed on the readings: no wake");

    let (case, verify) = ran(conn);
    cases::resolve(conn, case, "codescope:d_1", 20_000).unwrap();
    record(conn, verify, &Reading::Down, 70_000).unwrap();
    assert_eq!(status(conn, verify), "dropped");
}

#[test]
fn a_case_with_no_monitor_of_the_probe_is_said_to_be_unverifiable() {
    let store = Store::in_memory().unwrap();
    let conn = store.conn();
    let (case, _) = case_and_wake(conn);
    conn.execute("UPDATE case_subjects SET subject = 'mail:thread/7' WHERE case_id = ?1", [case])
        .unwrap();
    let body = json!({ "action": "docker.restart", "argv": ["docker"], "commits": {} });
    let run = runs::queue(conn, case, "sentinel", None, None, &body, "ssh-exec", false, 2_000)
        .unwrap();
    assert_eq!(schedule(conn, run, &spec(), 3_000).unwrap(), None);
    let data: String = conn
        .query_row(
            "SELECT data FROM timeline WHERE case_id = ?1 AND kind = 'verify'",
            [case],
            |row| row.get(0),
        )
        .unwrap();
    assert!(data.contains("holds no monitor of kuma"), "{data}");
}

#[test]
fn a_reading_is_the_monitors_status_in_metrics() {
    let monitor = |id, status| Monitor {
        id,
        status,
        labels: Default::default(),
    };
    let metrics = Ok(vec![
        monitor(12, 1.0),
        monitor(13, 0.0),
        monitor(14, 2.0),
        monitor(15, 3.0),
        monitor(17, 1.5),
    ]);
    for (subject, reading) in [
        ("kuma:monitor/12", Reading::Up),
        ("kuma:monitor/13", Reading::Down),
        ("kuma:monitor/14", Reading::Pending),
        ("kuma:monitor/15", Reading::Maintenance),
        ("kuma:monitor/16", Reading::Missing),
        ("kuma:monitor/17", Reading::Unreadable("Kuma gave monitor_status 1.5".into())),
        ("kuma:monitor/x", Reading::Missing),
    ] {
        assert_eq!(reading_of(&metrics, subject), reading, "{subject}");
    }
    let failed = Err("kuma.lan refuses the metrics key".to_string());
    assert_eq!(
        reading_of(&failed, "kuma:monitor/12"),
        Reading::Unreadable("kuma.lan refuses the metrics key".into())
    );
}

/// A second action run on `case`, started and not yet ended.
fn ran_again(conn: &Connection, case: i64) -> i64 {
    let body =
        json!({ "action": "docker.restart", "argv": ["docker"], "commits": { "bots": "c1" } });
    let run = runs::queue(conn, case, "sentinel", None, None, &body, "ssh-exec", false, 20_000)
        .unwrap();
    runs::take(conn, Some("c1"), 20_000).unwrap();
    run
}

#[test]
fn readings_held_are_no_evidence_once_a_later_action_ran_without_holding() {
    let store = Store::in_memory().unwrap();
    let conn = store.conn();
    let (case, first) = ran(conn);
    for _ in 0..4 {
        record(conn, first, &Reading::Up, 70_000).unwrap();
    }
    assert_eq!(evidence(conn, case).unwrap(), Evidence::Held(first));
    let later = ran_again(conn, case);
    let failed = Ran {
        exit_code: Some(1),
        ..Ran::default()
    };
    runs::finish(conn, later, &failed, 30_000).unwrap();
    assert_eq!(evidence(conn, case).unwrap(), Evidence::None, "a later run failed");

    let (case, first) = ran(conn);
    resolve_when_held(conn, first).unwrap();
    let later = ran_again(conn, case);
    runs::finish(conn, later, &Ran { exit_code: Some(0), ..Ran::default() }, 30_000).unwrap();
    let second = schedule(conn, later, &spec(), 30_000).unwrap().unwrap();
    record(conn, second, &Reading::Down, 90_000).unwrap();
    for _ in 0..4 {
        record(conn, first, &Reading::Up, 100_000).unwrap();
    }
    assert_eq!(status(conn, first), "held");
    assert_ne!(case_status(conn, case), CaseStatus::Resolved, "the newer verify failed");
}

#[test]
fn a_case_reopened_or_that_let_its_monitor_go_has_no_evidence_from_before() {
    let store = Store::in_memory().unwrap();
    let conn = store.conn();
    let (case, verify) = ran(conn);
    resolve_when_held(conn, verify).unwrap();
    cases::resolve(conn, case, "codescope:d_1", 20_000).unwrap();
    cases::reopen(conn, case, "codescope:d_1", 30_000).unwrap();
    assert_eq!(status(conn, verify), "dropped");
    assert_eq!(due(conn, 10_000_000).unwrap(), []);
    assert_eq!(evidence(conn, case).unwrap(), Evidence::None);

    let (case, verify) = ran(conn);
    for _ in 0..4 {
        record(conn, verify, &Reading::Up, 70_000).unwrap();
    }
    conn.execute("UPDATE case_subjects SET until = 80000 WHERE case_id = ?1", [case]).unwrap();
    assert_eq!(evidence(conn, case).unwrap(), Evidence::None, "it holds no monitor now");
}
