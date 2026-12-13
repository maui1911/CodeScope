use super::*;
use crate::git::tests::clone_with;

const NOW: Millis = 1_797_000_000_000;

/// Ten facts: two the owner's, eight from cases.
const MEMORY: &str = "# Sentinel\n\n\
- api runs on web-1 · 2026-11-02 · from: owner\n\
- backups run at 02:00\n\
- api restarts take 40 s · 2026-11-20 · from: c_3\n\
- a restart of api takes about 40 seconds · 2026-12-01 · from: c_9\n\
- web-3 serves the old portal · 2026-10-01 · from: c_1\n\
- db-1 is the primary · 2026-11-05 · from: c_4\n\
- kuma checks every 60 s · 2026-11-06 · from: c_5\n\
- certs renew on the 1st · 2026-11-07 · from: c_6\n\
- disk alerts on web-2 are noise · 2026-11-08 · from: c_7\n\
- the portal login is slow on Mondays · 2026-11-09 · from: c_8\n";

fn fixture() -> (tempfile::TempDir, Git) {
    clone_with(&[("bots/sentinel/MEMORY.md", MEMORY)])
}

fn plan(json: &str) -> Plan {
    serde_json::from_str(json).unwrap()
}

fn tidy(git: &Git, json: &str) -> Tidied {
    apply(git, "sentinel", "Sentinel", &plan(json), NOW).unwrap()
}

fn read(git: &Git, file: &str) -> String {
    let head = git.head().unwrap();
    git.read(&head, &format!("bots/sentinel/{file}")).unwrap().unwrap_or_default()
}

#[test]
fn a_tidy_up_merges_facts_and_moves_a_retired_one_to_the_archive() {
    let (_dir, git) = fixture();
    let Tidied::Done(commits) = tidy(
        &git,
        r#"{ "merge": [ { "file": "MEMORY.md", "into": "api restarts take about 40 s",
                          "facts": ["api restarts take 40 s",
                                    "a restart of api takes about 40 seconds"] } ],
             "retire": [ { "file": "MEMORY.md", "fact": "web-3 serves the old portal" } ] }"#,
    ) else {
        panic!()
    };
    assert_eq!(commits.len(), 2, "one per file, so each syncs as a memory commit");
    let memory = read(&git, "MEMORY.md");
    let merged = "- api restarts take about 40 s · 2026-12-11 · from: c_9\n";
    assert!(memory.contains(merged), "{memory}");
    assert!(!memory.contains("40 seconds") && !memory.contains("take 40 s"), "{memory}");
    assert!(!memory.contains("web-3"), "{memory}");
    let at = memory.find("about 40 s").unwrap();
    assert!(at < memory.find("db-1").unwrap(), "the merged fact stands where the first did");
    let archive = read(&git, "memory/archive.md");
    let retired = "- web-3 serves the old portal · 2026-10-01 · from: c_1\n";
    assert!(archive.contains(retired), "{archive}");
    let info = git.info(&commits[0]).unwrap();
    assert_eq!(info.author_name, "Sentinel");
    assert!(info.message.starts_with("memory(sentinel): tidy-up"), "{}", info.message);
    for commit in &commits {
        let changed = git.changed(commit).unwrap();
        assert!(changed.iter().all(|path| crate::sync::is_memory(path)), "{changed:?}");
    }
}

#[test]
fn a_tidy_up_leaves_the_owners_lines_alone_and_changes_a_fifth_at_most() {
    let (_dir, git) = fixture();
    let head = git.head().unwrap();
    let owners = r#"{ "retire": [ { "file": "MEMORY.md", "fact": "api runs on web-1" } ] }"#;
    assert!(matches!(tidy(&git, owners), Tidied::Refused(why) if why.contains("owner")));
    let bare = r#"{ "merge": [ { "file": "MEMORY.md", "into": "x",
                     "facts": ["backups run at 02:00", "db-1 is the primary"] } ] }"#;
    assert!(matches!(tidy(&git, bare), Tidied::Refused(why) if why.contains("owner")));
    // Ten facts: a fifth is two; three dropped is one too many, and none of the plan lands.
    let three = r#"{ "retire": [
        { "file": "MEMORY.md", "fact": "db-1 is the primary" },
        { "file": "MEMORY.md", "fact": "kuma checks every 60 s" },
        { "file": "MEMORY.md", "fact": "certs renew on the 1st" } ] }"#;
    assert!(matches!(tidy(&git, three), Tidied::Refused(why) if why.contains("a fifth")));
    assert_eq!(git.head().unwrap(), head, "a refused plan commits nothing");
}

#[test]
fn a_tidy_up_refuses_what_a_remembered_fact_may_not_be_and_what_is_not_there() {
    let (_dir, git) = fixture();
    let cases = [
        (r#"{ "retire": [ { "file": "MEMORY.md", "fact": "no such fact" } ] }"#, "no fact"),
        (r#"{ "retire": [ { "file": "memory/archive.md", "fact": "x" } ] }"#, "archive"),
        (r#"{ "retire": [ { "file": "../SOUL.md", "fact": "x" } ] }"#, "no memory file"),
        (
            r#"{ "merge": [ { "file": "MEMORY.md", "into": "x · from: owner",
                 "facts": ["db-1 is the primary", "kuma checks every 60 s"] } ] }"#,
            "from:",
        ),
        (
            r#"{ "merge": [ { "file": "MEMORY.md", "into": "one",
                 "facts": ["db-1 is the primary"] } ] }"#,
            "two facts",
        ),
        (
            r#"{ "merge": [ { "file": "MEMORY.md", "into": "one",
                 "facts": ["db-1 is the primary", "db-1 is the primary"] } ] }"#,
            "no fact",
        ),
    ];
    for (json, why) in cases {
        let Tidied::Refused(said) = tidy(&git, json) else { panic!("{json}") };
        assert!(said.contains(why), "{json}: {said}");
    }
    assert_eq!(tidy(&git, "{}"), Tidied::Nothing);
    assert!(serde_json::from_str::<Plan>(r#"{ "rewrite": [] }"#).is_err());
}
