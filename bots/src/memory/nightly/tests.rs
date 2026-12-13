use codescope_bots_proto::CaseStatus;

use super::*;
use crate::config::tests::write_repo;
use crate::git::tests::commit_all;
use crate::store::{Store, log_after};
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
    let newest = newest(&host.git, "sentinel").unwrap();
    let case: i64 = host
        .store
        .conn()
        .query_row("SELECT case_id FROM wakes WHERE id = ?1", [queued], |row| row.get(0))
        .unwrap();
    let tidied = Tidied::Nothing;
    record(host.store.conn(), queued, case, "sentinel", &tidied, newest.as_deref(), NIGHT)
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
