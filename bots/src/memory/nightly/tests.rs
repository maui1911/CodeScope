use codescope_bots_proto::CaseStatus;

use super::*;
use crate::config::tests::write_repo;
use crate::git::tests::commit_all;
use crate::store::{Store, log_after};
use crate::wakes::Outcome;
use crate::time::{DAY, HOUR, MINUTE};

/// 2026-12-13T12:00:00Z.
const NOON: Millis = 1_797_163_200_000;
/// 2026-12-14T03:30:00Z, the next tidy-up.
const NIGHT: Millis = NOON + 15 * HOUR + 30 * MINUTE;

fn memory(facts: usize) -> String {
    let mut text = "# Memory\n- web-1 runs the API\n".to_string();
    for at in 1..facts {
        text.push_str(&format!("- fact {at} · 2026-12-0{} · from: c_{at}\n", at % 9 + 1));
    }
    text
}

struct Host {
    store: Store,
    repo: Repo,
    git: Git,
    _dir: tempfile::TempDir,
}

impl Host {
    /// Sentinel with `facts` facts, one of them its owner's.
    fn new(facts: usize) -> Self {
        let dir = tempfile::tempdir().unwrap();
        write_repo(dir.path());
        std::fs::write(dir.path().join("bots/sentinel/MEMORY.md"), memory(facts)).unwrap();
        let git = commit_all(dir.path());
        let repo = Repo::at(&git, &git.head().unwrap()).unwrap();
        Host { store: Store::in_memory().unwrap(), repo, git, _dir: dir }
    }

    fn due(&mut self, now: Millis) -> Vec<i64> {
        let tx = self.store.begin().unwrap();
        let queued = due(&tx, &self.repo, &self.git, now).unwrap();
        tx.commit().unwrap();
        queued
    }

    /// The tidy-up's wake and its case, queued the first night.
    fn tidy(&mut self) -> (i64, i64) {
        self.due(NOON);
        let wake = self.due(NIGHT + MINUTE)[0];
        let case = self
            .store
            .conn()
            .query_row("SELECT case_id FROM wakes WHERE id = ?1", [wake], |row| row.get(0))
            .unwrap();
        (wake, case)
    }

    /// An owner's message on `case`, which queues an ordinary wake.
    fn owner_says(&self, case: i64, priority: Priority, now: Millis) -> i64 {
        let conn = self.store.conn();
        let event = router::record_host_event(
            conn,
            &format!("m@{now}"),
            "message",
            "host:chat/sentinel",
            Origin::Owner,
            json!({}),
            now,
        )
        .unwrap();
        wakes::enqueue(conn, case, "sentinel", event, None, priority, false, now)
            .unwrap()
            .unwrap()
    }

    fn start(&self, now: Millis) -> wakes::Started {
        wakes::start_next(self.store.conn(), &self.repo, &|_| true, now).unwrap().unwrap()
    }

    fn queued(&self) -> Vec<(i64, Option<String>)> {
        let conn = self.store.conn();
        let mut stmt = conn
            .prepare("SELECT id, purpose FROM wakes WHERE status = 'queued' ORDER BY id")
            .unwrap();
        let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?))).unwrap();
        rows.collect::<rusqlite::Result<_>>().unwrap()
    }

    /// Adds a fact to Sentinel's memory and commits it; returns the commit.
    fn remember(&self, fact: &str) -> String {
        let file = self._dir.path().join("bots/sentinel/MEMORY.md");
        let mut text = std::fs::read_to_string(&file).unwrap();
        text.push_str(&format!("- {fact} · 2026-12-13 · from: c_99\n"));
        std::fs::write(&file, text).unwrap();
        commit_all(self._dir.path()).head().unwrap()
    }

    fn logged(&self, kind: &str) -> Vec<Value> {
        log_after(self.store.conn(), 0, 100)
            .unwrap()
            .into_iter()
            .filter(|entry| entry.kind == kind)
            .map(|entry| entry.data)
            .collect()
    }
}

#[test]
fn each_night_a_bot_whose_memory_changed_gets_a_tidy_up_wake_without_tools() {
    let mut host = Host::new(12);
    assert!(host.due(NOON).is_empty(), "the tidy-up starts from now");
    assert!(host.due(NIGHT - MINUTE).is_empty());
    let queued = host.due(NIGHT + MINUTE);
    assert_eq!(queued.len(), 1);
    assert!(host.due(NIGHT + 2 * MINUTE).is_empty(), "once a night");
    let conn = host.store.conn();
    let (case, purpose, priority): (i64, String, String) = conn
        .query_row(
            "SELECT case_id, purpose, priority FROM wakes WHERE id = ?1",
            [queued[0]],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!((purpose.as_str(), priority.as_str()), ("tidy", "background"));
    let case = cases::get(conn, case).unwrap().unwrap();
    assert_eq!(case.title, "Memory tidy-up");
    assert_eq!(case.kind, CaseKind::Chat);
    let started = wakes::start_next(conn, &host.repo, &|_| true, NIGHT + 2 * MINUTE).unwrap();
    let started = started.unwrap();
    assert!(started.tidy, "the runner knows to give it no tools");
    assert_eq!(started.events.len(), 1);
}

#[test]
fn a_small_or_unchanged_memory_is_not_tidied() {
    let mut host = Host::new(9);
    host.due(NOON);
    assert!(host.due(NIGHT + MINUTE).is_empty());
    let skipped = host.logged("memory.tidy_skipped");
    assert!(skipped[0]["why"].as_str().unwrap().contains("9 facts"), "{skipped:?}");
    let mut host = Host::new(12);
    host.due(NOON);
    let queued = host.due(NIGHT + MINUTE)[0];
    host.start(NIGHT + MINUTE);
    let seen = newest(&host.git, "sentinel").unwrap();
    let case: i64 = host
        .store
        .conn()
        .query_row("SELECT case_id FROM wakes WHERE id = ?1", [queued], |row| row.get(0))
        .unwrap();
    let tidied = Tidied::Nothing;
    record(host.store.conn(), queued, case, "sentinel", &tidied, seen.as_deref(), NIGHT)
        .unwrap();
    let case = cases::get(host.store.conn(), case).unwrap().unwrap();
    assert_eq!(case.status, CaseStatus::Resolved, "the case closes with the tidy-up");
    assert_eq!(host.logged("memory.tidied")[0]["outcome"], "nothing");
    assert!(host.due(NIGHT + DAY + MINUTE).is_empty(), "nothing changed since");
    let skipped = host.logged("memory.tidy_skipped");
    assert!(skipped[0]["why"].as_str().unwrap().contains("not changed"), "{skipped:?}");
}

#[test]
fn the_host_json_names_the_time_and_no_watch_takes_the_hosts_key() {
    let mut host = Host::new(12);
    host.repo.host.tidy = Some(crate::config::Schedule {
        cron: "0 13 * * *".into(),
        tz: "UTC".into(),
        grace: None,
    });
    host.due(NOON);
    assert_eq!(host.due(NOON + HOUR + MINUTE).len(), 1);
    let dir = tempfile::tempdir().unwrap();
    write_repo(dir.path());
    std::fs::write(
        dir.path().join("bots/sentinel/watches.json"),
        r#"[{ "id": "~tidy", "schedule": { "cron": "0 1 * * *", "tz": "UTC" }, "prompt": "p" }]"#,
    )
    .unwrap();
    let error = format!("{:#}", Repo::load(dir.path()).unwrap_err());
    assert!(error.contains("starts with ~ is the host's"), "{error}");
}

#[test]
fn the_instructions_list_each_fact_mark_the_owners_and_give_the_limit() {
    let host = Host::new(12);
    let head = host.git.head().unwrap();
    let text = instructions(&host.git, &head, "sentinel", "Sentinel", "n0nce").unwrap();
    assert!(text.starts_with("[host n0nce: memory tidy-up]\n"), "{text}");
    assert!(text.contains("- web-1 runs the API (your owner's: leave it)\n"), "{text}");
    assert!(text.contains("- fact 3 (from c_3)\n"), "{text}");
    assert!(text.contains("Drop 2 facts at most"), "{text}");
    assert!(text.contains("[host n0nce: the file MEMORY.md]\n<<<"), "{text}");
}

#[test]
fn the_plan_is_read_from_the_answer_fenced_or_bare() {
    let fenced = "Here:\n```json\n{\"retire\": [{\"file\": \"MEMORY.md\", \"fact\": \"x\"}]}\n```";
    assert_eq!(plan_of(fenced).unwrap().retire[0].fact, "x");
    assert_eq!(plan_of("{}").unwrap(), Plan::default());
    assert!(plan_of("Nothing to do.").unwrap_err().contains("no JSON object"));
    let unknown = plan_of(r#"{"delete": []}"#).unwrap_err();
    assert!(unknown.contains("does not read"), "{unknown}");
}

#[test]
fn a_tidy_wake_takes_only_its_own_event_and_an_ordinary_wake_never_takes_it() {
    let mut host = Host::new(12);
    let (tidy, case) = host.tidy();
    host.owner_says(case, Priority::Background, NIGHT + 2 * MINUTE);
    let started = host.start(NIGHT + 3 * MINUTE);
    assert_eq!((started.wake, started.tidy), (tidy, true));
    assert_eq!(started.events.len(), 1, "the owner's message waits for an ordinary wake");
    let conn = host.store.conn();
    wakes::finish(conn, tidy, &Outcome::Done, NIGHT + 4 * MINUTE).unwrap();
    let started = host.start(NIGHT + 5 * MINUTE);
    assert!(!started.tidy);
    assert_eq!(started.events.len(), 1, "it has the owner's message");

    let mut host = Host::new(12);
    let (tidy, case) = host.tidy();
    host.owner_says(case, Priority::Normal, NIGHT + 2 * MINUTE);
    let started = host.start(NIGHT + 3 * MINUTE);
    assert!(!started.tidy);
    assert_eq!(started.events.len(), 1, "not the tidy-up's event");
    let conn = host.store.conn();
    wakes::finish(conn, started.wake, &Outcome::Done, NIGHT + 4 * MINUTE).unwrap();
    assert_eq!(host.queued(), [(tidy, Some("tidy".to_string()))], "no empty wake for it");
}

#[test]
fn a_retry_keeps_the_tidy_wake_and_the_owners_wake_apart() {
    let mut host = Host::new(12);
    let (tidy, case) = host.tidy();
    let started = host.start(NIGHT + 2 * MINUTE);
    assert_eq!(started.wake, tidy);
    let ordinary = host.owner_says(case, Priority::Normal, NIGHT + 3 * MINUTE);
    let failed = Outcome::Failed("exit 1".into());
    wakes::finish(host.store.conn(), tidy, &failed, NIGHT + 4 * MINUTE).unwrap();
    let queued = host.queued();
    assert!(queued.contains(&(tidy, Some("tidy".to_string()))), "{queued:?}");
    assert!(queued.contains(&(ordinary, None)), "the owner's wake stays: {queued:?}");
}

#[test]
fn the_tidy_up_leaves_its_case_open_while_the_owner_waits_on_it() {
    let mut host = Host::new(12);
    let (tidy, case) = host.tidy();
    host.start(NIGHT + 2 * MINUTE);
    let ordinary = host.owner_says(case, Priority::Normal, NIGHT + 3 * MINUTE);
    let seen = newest(&host.git, "sentinel").unwrap();
    let conn = host.store.conn();
    record(conn, tidy, case, "sentinel", &Tidied::Nothing, seen.as_deref(), NIGHT).unwrap();
    let status = cases::get(conn, case).unwrap().unwrap().status;
    assert_eq!(status, CaseStatus::Open);
    assert!(host.queued().contains(&(ordinary, None)));
}

#[test]
fn a_refused_plan_is_tried_again_the_next_night() {
    let mut host = Host::new(12);
    let (tidy, case) = host.tidy();
    let seen = newest(&host.git, "sentinel").unwrap();
    let refused = Tidied::Refused("its plan does not read".into());
    record(host.store.conn(), tidy, case, "sentinel", &refused, seen.as_deref(), NIGHT)
        .unwrap();
    assert_eq!(host.due(NIGHT + DAY + MINUTE).len(), 1);
}

#[test]
fn a_memory_change_the_tidy_up_never_saw_is_tidied_the_next_night() {
    let mut host = Host::new(12);
    let (tidy, case) = host.tidy();
    let seen = newest(&host.git, "sentinel").unwrap();
    // Its own commits do not count as a change.
    let own = host.remember("merged by the tidy-up");
    let done = Tidied::Done(vec![own]);
    record(host.store.conn(), tidy, case, "sentinel", &done, seen.as_deref(), NIGHT).unwrap();
    assert!(host.due(NIGHT + DAY + MINUTE).is_empty(), "its own commit is no change");

    let mut host = Host::new(12);
    let (tidy, case) = host.tidy();
    let seen = newest(&host.git, "sentinel").unwrap();
    host.remember("learnt while the tidy-up ran");
    let own = host.remember("merged by the tidy-up");
    let done = Tidied::Done(vec![own]);
    record(host.store.conn(), tidy, case, "sentinel", &done, seen.as_deref(), NIGHT).unwrap();
    assert_eq!(host.due(NIGHT + DAY + MINUTE).len(), 1, "a fact it never saw");
}
