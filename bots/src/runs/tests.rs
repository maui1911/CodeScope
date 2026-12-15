use super::*;

use crate::cases::Answer;
use crate::store::Store;
use crate::tools::tests::case_and_wake;

fn body(commit: &str) -> Value {
    json!({ "action": "docker.restart", "input": { "host": "web-1", "container": "api" },
            "host": "web-1", "argv": ["docker", "restart", "api"],
            "commits": { "bots": commit } })
}

fn count(conn: &Connection, sql: &str) -> i64 {
    conn.query_row(sql, [], |row| row.get(0)).unwrap()
}

fn status(conn: &Connection, run: i64) -> String {
    conn.query_row("SELECT status FROM runs WHERE id = ?1", [run], |row| row.get(0))
        .unwrap()
}

fn timeline(conn: &Connection, case: i64) -> Vec<Value> {
    let mut stmt = conn
        .prepare("SELECT data FROM timeline WHERE case_id = ?1 AND kind = 'action' ORDER BY id")
        .unwrap();
    let rows = stmt.query_map([case], |row| row.get::<_, String>(0)).unwrap();
    rows.map(|data| serde_json::from_str(&data.unwrap()).unwrap()).collect()
}

const QUEUED_WAKES: &str = "SELECT COUNT(*) FROM wakes WHERE status = 'queued'";
const CASE_EVENTS: &str = "SELECT COUNT(*) FROM case_events";

#[test]
fn a_result_in_a_chat_is_as_pressing_as_the_owner_who_waits_for_it() {
    for (kind, expected) in [("chat", "urgent"), ("support", "normal")] {
        let store = Store::in_memory().unwrap();
        let conn = store.conn();
        let (case, wake) = case_and_wake(conn);
        conn.execute("UPDATE cases SET kind = ?1, priority = 'normal'", [kind]).unwrap();
        let body = body("c1");
        let run = queue(conn, case, "sentinel", Some(wake), None, &body, "ssh-exec", false, 2_000)
            .unwrap();
        take(conn, Some("c1"), 3_000).unwrap().unwrap();
        finish(conn, run, &Ran { exit_code: Some(0), ..Ran::default() }, 4_000).unwrap();
        let queued = "SELECT priority FROM wakes WHERE status = 'queued'";
        let priority: String = conn.query_row(queued, [], |row| row.get(0)).unwrap();
        assert_eq!(priority, expected, "{kind}");
    }
}

#[test]
fn a_run_records_its_intent_before_it_starts_and_its_result_wakes_the_bot() {
    let store = Store::in_memory().unwrap();
    let conn = store.conn();
    let (case, wake) = case_and_wake(conn);
    let run = queue(conn, case, "sentinel", Some(wake), None, &body("c1"), "ssh-exec", false, 2_000)
        .unwrap();
    assert_eq!(status(conn, run), "queued");

    let started = take(conn, Some("c1"), 3_000).unwrap().unwrap();
    assert_eq!((started.id, started.case, started.runner.as_str()), (run, case, "ssh-exec"));
    assert_eq!(started.body["argv"], json!(["docker", "restart", "api"]));
    assert_eq!(status(conn, run), "running", "the intent is on record before the runner starts");
    assert_eq!(take(conn, Some("c1"), 3_000).unwrap(), None, "a running run is not taken twice");

    let ran = Ran {
        exit_code: Some(0),
        output: "api\n".into(),
        ..Ran::default()
    };
    finish(conn, run, &ran, 4_000).unwrap();
    assert_eq!(status(conn, run), "done");
    let entries = timeline(conn, case);
    let states: Vec<&str> = entries.iter().map(|e| e["status"].as_str().unwrap()).collect();
    assert_eq!(states, ["queued", "running", "done"]);
    assert_eq!(entries[2]["output"], json!("api\n"));
    assert_eq!(entries[2]["host"], json!("web-1"));
    assert_eq!(count(conn, QUEUED_WAKES), 1, "the result wakes the bot");
    let event: String = conn
        .query_row("SELECT kind FROM events ORDER BY id DESC LIMIT 1", [], |row| row.get(0))
        .unwrap();
    assert_eq!(event, "action.finished");
    // A later wake reads its history against instructions written after it, and Phase 2's run
    // saw a bot take its own run's result for a second run of it: the event names its wake.
    let event: String = conn
        .query_row("SELECT data FROM events ORDER BY id DESC LIMIT 1", [], |row| row.get(0))
        .unwrap();
    let event: Value = serde_json::from_str(&event).unwrap();
    assert_eq!(event["queued_by"], json!(crate::store::wake_ref(wake)));
    assert_eq!(entries[2].get("queued_by"), None, "the timeline shows the run as it was");

    let failing = queue(conn, case, "sentinel", None, None, &body("c1"), "ssh-exec", false, 5_000)
        .unwrap();
    take(conn, Some("c1"), 5_000).unwrap();
    let ran = Ran {
        exit_code: Some(1),
        output: "no such container\n".into(),
        error: None,
        uncertain: false,
        ..Ran::default()
    };
    finish(conn, failing, &ran, 6_000).unwrap();
    assert_eq!(status(conn, failing), "failed");

    let slow = queue(conn, case, "sentinel", None, None, &body("c1"), "ssh-exec", false, 7_000)
        .unwrap();
    take(conn, Some("c1"), 7_000).unwrap();
    let ran = Ran {
        exit_code: None,
        output: String::new(),
        error: Some("stopped after 5 minutes".into()),
        uncertain: true,
        ..Ran::default()
    };
    finish(conn, slow, &ran, 8_000).unwrap();
    assert_eq!(status(conn, slow), "unknown", "a run stopped at its limit may have taken effect");
    let purpose = HostPurpose::UnknownOutcome { run: Some(slow) };
    assert!(cases::open_host_ask(conn, case, purpose).unwrap().is_some());
}

/// The stale-approver (security.md §8): a run approved before the bots repo, its policy or its
/// playbook moved on.
#[test]
fn the_stale_approver_gets_nothing_run_once_the_bots_repo_moved_on() {
    let store = Store::in_memory().unwrap();
    let conn = store.conn();
    let (case, _) = case_and_wake(conn);
    let stale = queue(conn, case, "sentinel", None, None, &body("old"), "ssh-exec", false, 2_000)
        .unwrap();
    let fresh = queue(conn, case, "sentinel", None, None, &body("new"), "ssh-exec", false, 2_000)
        .unwrap();
    let started = take(conn, Some("new"), 3_000).unwrap().unwrap();
    assert_eq!(started.id, fresh);
    assert_eq!(status(conn, stale), "stale");
    let entry = &timeline(conn, case)[2];
    assert_eq!(entry["status"], json!("stale"));
    assert!(entry["error"].as_str().unwrap().contains("moved on from old to new"), "{entry}");
    assert_eq!(count(conn, QUEUED_WAKES), 1, "the bot hears it did not run");
}

#[test]
fn after_a_restart_an_idempotent_run_starts_again_and_any_other_asks_the_owner() {
    let store = Store::in_memory().unwrap();
    let conn = store.conn();
    let (case, _) = case_and_wake(conn);
    let again = queue(conn, case, "sentinel", None, None, &body("c1"), "ssh-exec", true, 2_000)
        .unwrap();
    take(conn, Some("c1"), 3_000).unwrap();
    assert_eq!(recover(conn, 4_000).unwrap(), [again]);
    assert_eq!(status(conn, again), "queued");
    for at in [5_000, 6_000] {
        take(conn, Some("c1"), at).unwrap();
        recover(conn, at).unwrap();
    }
    assert_eq!(status(conn, again), "unknown", "three tries, then the owner");

    let once = queue(conn, case, "sentinel", None, None, &body("c1"), "ssh-exec", false, 7_000)
        .unwrap();
    take(conn, Some("c1"), 7_000).unwrap();
    assert_eq!(recover(conn, 8_000).unwrap(), Vec::<i64>::new());
    assert_eq!(status(conn, once), "unknown");
    let entry = timeline(conn, case).pop().unwrap();
    assert!(entry["error"].as_str().unwrap().contains("might do it twice"), "{entry}");

    let ask = cases::open_host_ask(conn, case, HostPurpose::UnknownOutcome { run: Some(once) })
        .unwrap()
        .expect("the host asks the owner");
    let question: String = conn
        .query_row("SELECT question FROM asks WHERE id = ?1", [ask], |row| row.get(0))
        .unwrap();
    assert!(question.contains("docker restart api"), "{question}");
    let open = "SELECT COUNT(*) FROM asks WHERE status = 'open'";
    assert_eq!(count(conn, open), 2, "an ask for each run, the one after three tries too");
    let asked: i64 = conn
        .query_row("SELECT run_id FROM asks WHERE id = ?1", [ask], |row| row.get(0))
        .unwrap();
    assert_eq!(asked, once, "the ask names its run");
    let before = count(conn, CASE_EVENTS);
    cases::answer_ask(conn, ask, &Answer::Option("B".into()), "codescope:d_1", 9_000).unwrap();
    assert_eq!(count(conn, CASE_EVENTS), before + 1, "the answer goes to the bot");
    assert_eq!(count(conn, QUEUED_WAKES), 1, "in the wake already waiting");
}

#[test]
fn ssh_failing_after_the_command_went_out_is_an_unknown_outcome_and_before_it_a_failure() {
    let ssh = |code, said: &str| {
        ssh_ended(Ran { exit_code: Some(code), output: said.into(), ..Ran::default() })
    };
    for before in [
        "ssh: connect to host web-1 port 22: Connection timed out\n",
        "ssh: connect to host web-1 port 22: Connection refused\n",
        "Connection timed out during banner exchange\n",
        "kex_exchange_identification: read: Connection reset by peer\n",
        "Host key verification failed.\n",
        "bot-actor@web-1: Permission denied (publickey).\n",
        "ssh: Could not resolve hostname web-9: Name or service not known\n",
    ] {
        let ran = ssh(255, before);
        assert!(!ran.uncertain, "{before}");
        assert!(ran.error.as_deref().unwrap().contains("nothing ran"), "{before}");
    }
    for after in [
        "Connection to web-1 closed by remote host.\n",
        "client_loop: send disconnect: Broken pipe\n",
        "Timeout, server web-1 not responding.\n",
        "",
    ] {
        let ran = ssh(255, after);
        assert!(ran.uncertain, "{after:?}");
        assert!(ran.error.as_deref().unwrap().contains("unknown"), "{after:?}");
    }
    // Once bot-actor said it starts the command, what follows may be the command's own.
    let started = ssh(255, "bot-actor: running docker.restart\nPermission denied\n");
    assert!(started.uncertain, "the command's words are not ssh's");
    let refused = ssh(2, "bot-actor: refused: 'id' is not one action\n");
    assert!(!refused.uncertain && refused.error.is_none(), "bot-actor's own exit stays as it is");
    assert!(!ssh(0, "").uncertain);
}

#[test]
fn an_action_goes_to_bot_actor_as_its_id_with_only_known_hosts_and_no_agent() {
    let args = ssh_args(
        std::path::Path::new("/etc/codescope-bots/secrets/bot-actor-key"),
        std::path::Path::new("/etc/codescope-bots/known_hosts"),
        "web-1",
        "docker.restart",
    );
    let line = args.join(" ");
    for part in [
        "-i /etc/codescope-bots/secrets/bot-actor-key",
        "-o BatchMode=yes",
        "-o StrictHostKeyChecking=yes",
        "-o UserKnownHostsFile=/etc/codescope-bots/known_hosts",
        "-o ForwardAgent=no",
        "-l bot-actor -- web-1 docker.restart",
    ] {
        assert!(line.contains(part), "{line}");
    }
    assert!(line.ends_with("-- web-1 docker.restart"), "the input goes on stdin: {line}");
}

/// A proposal of `infra.apply` on option A of a fresh ask, being checked, and its check run.
fn checking(conn: &Connection) -> (i64, i64, i64) {
    let ask = crate::proposals::tests::open_ask(conn);
    let case: i64 = conn.query_row("SELECT case_id FROM asks WHERE id = ?1", [ask], |r| r.get(0))
        .unwrap();
    let action = crate::proposals::tests::apply_role();
    let resolved = action.resolve(&json!({ "host": "web-1" })).unwrap();
    let mut draft = crate::proposals::draft(&action, &resolved, "A", Some("c1"), 1_000);
    let source = crate::config::RepoSource { url: "git@example.com:infra.git".into(),
                                             branch: "main".into() };
    crate::ansible::add_source(&mut draft.body, "infra", &source, true);
    let proposal = crate::proposals::insert_checking(conn, ask, &action.id, &draft, 1_000).unwrap();
    let check = queue_check(conn, case, "sentinel", None, proposal, &draft.body, "ansible", 1_000)
        .unwrap();
    (case, proposal, check)
}

fn proposal(conn: &Connection, id: i64) -> (String, String, Value) {
    conn.query_row("SELECT status, hash, body FROM proposals WHERE id = ?1", [id], |row| {
        Ok((row.get(0)?, row.get(1)?, serde_json::from_str(&row.get::<_, String>(2)?).unwrap()))
    })
    .unwrap()
}

#[test]
fn a_check_run_opens_its_proposal_with_the_commit_it_pinned_and_what_the_check_showed() {
    let store = Store::in_memory().unwrap();
    let conn = store.conn();
    let (case, id, check) = checking(conn);
    assert_eq!(proposal(conn, id).0, "checking");
    let started = take(conn, Some("c1"), 2_000).unwrap().unwrap();
    assert_eq!((started.id, started.kind.as_str()), (check, "check"));
    let wakes = count(conn, QUEUED_WAKES);

    let ran = Ran {
        exit_code: Some(0),
        output: "TASK [nginx]\nchanged: [web-1]\n-worker_processes 2;\n+worker_processes 4;\n"
            .into(),
        pinned: Some("9f2c41e".into()),
        ..Ran::default()
    };
    finish(conn, check, &ran, 3_000).unwrap();
    let (status, hash, body) = proposal(conn, id);
    assert_eq!(status, "open");
    assert_eq!(hash, crate::proposals::hash(&body), "the hash covers the check");
    assert_eq!(body["commits"], json!({ "bots": "c1", "infra": "9f2c41e" }));
    assert_eq!(body["check"]["digest"], json!(crate::proposals::digest(&ran.output)));
    assert!(body["check"]["output"].as_str().unwrap().contains("+worker_processes 4;"));
    assert_eq!(body["valid_until"], json!(crate::time::rfc3339(3_000 + 60 * 60_000)));
    assert_eq!(count(conn, QUEUED_WAKES), wakes, "the owner has it now, not the bot");
    let entry = timeline(conn, case).pop().unwrap();
    assert_eq!((entry["check"].clone(), entry["pinned"].clone()), (json!(true), json!("9f2c41e")));
}

#[test]
fn a_check_that_fails_or_never_ends_leaves_nothing_to_approve_and_tells_the_bot() {
    let store = Store::in_memory().unwrap();
    let conn = store.conn();
    let (_, id, check) = checking(conn);
    take(conn, Some("c1"), 2_000).unwrap();
    let wakes = count(conn, QUEUED_WAKES);
    let ran = Ran {
        exit_code: Some(2),
        output: "fatal: [web-1]: UNREACHABLE!\n".into(),
        pinned: Some("9f2c41e".into()),
        ..Ran::default()
    };
    finish(conn, check, &ran, 3_000).unwrap();
    assert_eq!(proposal(conn, id).0, "check_failed");
    assert_eq!(count(conn, QUEUED_WAKES), wakes + 1, "the bot hears it failed");

    let (_, id, check) = checking(conn);
    for at in [4_000, 5_000, 6_000] {
        take(conn, Some("c1"), at).unwrap();
        recover(conn, at).unwrap();
    }
    assert_eq!(status(conn, check), "failed", "a check that never ends is retried, then fails");
    assert_eq!(proposal(conn, id).0, "check_failed");
    assert_eq!(count(conn, "SELECT COUNT(*) FROM asks WHERE asker = 'host'"), 0, "no owner ask");
}

#[test]
fn a_failed_check_of_a_proposal_edited_since_tells_no_one() {
    let store = Store::in_memory().unwrap();
    let conn = store.conn();
    let (_, id, check) = checking(conn);
    take(conn, Some("c1"), 2_000).unwrap();
    conn.execute("UPDATE proposals SET status = 'revised' WHERE id = ?1", [id]).unwrap();
    let finished = "SELECT COUNT(*) FROM events WHERE kind = 'action.finished'";
    let ran = Ran { exit_code: Some(2), output: "fatal\n".into(), ..Ran::default() };
    finish(conn, check, &ran, 3_000).unwrap();
    assert_eq!(status(conn, check), "failed");
    assert_eq!(proposal(conn, id).0, "revised", "the edit's proposal stands");
    assert_eq!(count(conn, finished), 0, "no event reaches the bot");
}
