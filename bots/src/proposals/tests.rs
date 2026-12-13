use super::*;
use std::collections::BTreeMap;

use codescope_bots_proto::AskOption;

use crate::cases::{self, Answer, Asker, NewAsk};
use crate::store::Store;
use crate::tools::tests::case_and_wake;

/// `docker.restart` on a web server, with `effect`: ask by default, auto for `api`.
pub(crate) fn restart(effect: &str) -> Action {
    let dir = tempfile::tempdir().unwrap();
    let catalog = serde_json::json!([{
        "id": "docker.restart",
        "description": "Restart one container on a web server.",
        "runner": { "kind": "ssh-exec", "host": "{host}",
                    "argv": ["docker", "restart", "{container}"] },
        "input": { "host": "host", "container": "container" },
        "hosts": ["web-*"],
        "effect": effect,
        "policy": { "default": "ask" }
    }]);
    std::fs::write(dir.path().join("actions.json"), catalog.to_string()).unwrap();
    crate::actions::load(dir.path(), &BTreeMap::new()).unwrap()["docker.restart"].clone()
}

/// `infra.apply`: the infra repo's `site.yml` on one web server, checked first.
pub(crate) fn apply_role() -> Action {
    let dir = tempfile::tempdir().unwrap();
    let catalog = serde_json::json!([{
        "id": "infra.apply",
        "description": "Apply the infra playbook to one web server.",
        "runner": { "kind": "ansible", "repo": "infra", "playbook": "site.yml",
                    "args": ["--limit", "{host}"] },
        "input": { "host": "host" },
        "hosts": ["web-*"],
        "effect": "change",
        "policy": { "default": "ask" }
    }]);
    std::fs::write(dir.path().join("actions.json"), catalog.to_string()).unwrap();
    crate::actions::load(dir.path(), &BTreeMap::new()).unwrap()["infra.apply"].clone()
}

/// An open ask with options A and B on a fresh case; returns the ask.
pub(crate) fn open_ask(conn: &Connection) -> i64 {
    let (case, _) = case_and_wake(conn);
    let option = |key: &str| AskOption {
        key: key.into(),
        label: key.into(),
        detail: String::new(),
        recommended: false,
    };
    cases::open_ask(
        conn,
        &NewAsk {
            case,
            asker: Asker::Bot("sentinel"),
            question: "Restart the api?",
            options: vec![option("A"), option("B")],
            expires_at: None,
            on_expiry: None,
        },
        1_000,
    )
    .unwrap()
}

fn resolved(action: &Action, container: &str) -> Resolved {
    action
        .resolve(&json!({ "host": "web-1", "container": container }))
        .unwrap()
}

#[test]
fn a_proposal_carries_the_exact_bytes_and_a_hash_that_changes_with_any_of_them() {
    let action = restart("change");
    let api = draft(&action, &resolved(&action, "api"), "A", Some("a71f3d2"), 1_000);
    assert_eq!(api.body["argv"], json!(["docker", "restart", "api"]));
    assert_eq!(api.body["host"], json!("web-1"));
    assert_eq!(api.body["commits"], json!({ "bots": "a71f3d2" }));
    assert_eq!(api.body["valid_until"], json!(rfc3339(1_000 + 60 * MINUTE)));
    assert!(api.hash.starts_with("sha256:") && api.hash.len() == 7 + 64);
    assert_eq!(api.hash, hash(&api.body), "the same bytes give the same hash");
    let again = draft(&action, &resolved(&action, "api"), "A", Some("a71f3d2"), 1_000);
    assert_eq!(api.hash, again.hash);
    for other in [
        draft(&action, &resolved(&action, "web"), "A", Some("a71f3d2"), 1_000),
        draft(&action, &resolved(&action, "api"), "B", Some("a71f3d2"), 1_000),
        draft(&action, &resolved(&action, "api"), "A", Some("4be1c09"), 1_000),
        draft(&action, &resolved(&action, "api"), "A", Some("a71f3d2"), 2_000),
    ] {
        assert_ne!(api.hash, other.hash, "{}", other.body);
    }
    let irreversible = restart("irreversible");
    let short = draft(&irreversible, &resolved(&irreversible, "api"), "A", None, 1_000);
    assert_eq!(short.valid_until, 1_000 + 10 * MINUTE);
}

#[test]
fn a_proposal_is_approved_once_and_closes_with_its_ask_otherwise() {
    let store = Store::in_memory().unwrap();
    let conn = store.conn();
    let action = restart("change");

    let ask = open_ask(conn);
    let made = draft(&action, &resolved(&action, "api"), "A", None, 1_000);
    let id = insert(conn, ask, &action.id, &made, 1_000).unwrap();
    assert_eq!(on_option(conn, ask, "B").unwrap(), None);
    let open = on_option(conn, ask, "A").unwrap().unwrap();
    assert_eq!((open.id, open.effect, &open.hash), (id, Effect::Change, &made.hash));
    let view = of_ask(conn, ask).unwrap().unwrap();
    assert_eq!(view["id"], json!(proposal_ref(id)));
    assert_eq!(view["hash"], json!(made.hash));
    assert_eq!(view["status"], json!("open"));
    assert_eq!(view["argv"], made.body["argv"]);

    approve(conn, &open, "codescope", "codescope:d_1", 2_000).unwrap();
    cases::answer_ask(conn, ask, &Answer::Option("A".into()), "codescope:d_1", 2_000).unwrap();
    assert_eq!(of_ask(conn, ask).unwrap().unwrap()["status"], json!("approved"));
    let approvals: (i64, String) = conn
        .query_row("SELECT COUNT(*), MAX(hash) FROM approvals", [], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })
        .unwrap();
    assert_eq!(approvals, (1, made.hash.clone()));
    assert_eq!(on_option(conn, ask, "A").unwrap(), None, "approved is no longer open");

    let other = open_ask(conn);
    insert(conn, other, &action.id, &made, 1_000).unwrap();
    cases::answer_ask(conn, other, &Answer::Option("B".into()), "codescope:d_1", 2_000).unwrap();
    assert_eq!(of_ask(conn, other).unwrap().unwrap()["status"], json!("closed"));

    let late = open_ask(conn);
    insert(conn, late, &action.id, &made, 1_000).unwrap();
    expire(conn, &on_option(conn, late, "A").unwrap().unwrap(), 9_000_000).unwrap();
    assert_eq!(of_ask(conn, late).unwrap().unwrap()["status"], json!("expired"));
}

#[test]
fn a_hash_is_of_the_body_with_its_keys_sorted_in_any_build() {
    let mut body = serde_json::Map::new();
    body.insert("option".into(), serde_json::json!("A"));
    let mut commits = serde_json::Map::new();
    commits.insert("infra".into(), serde_json::json!("c2"));
    commits.insert("bots".into(), serde_json::json!("c1"));
    body.insert("commits".into(), serde_json::Value::Object(commits));
    body.insert("argv".into(), serde_json::json!([{ "z": 1, "a": 2 }]));
    let body = serde_json::Value::Object(body);
    let text = r#"{"argv":[{"a":2,"z":1}],"commits":{"bots":"c1","infra":"c2"},"option":"A"}"#;
    assert_eq!(super::canonical(&body), text);
    assert_eq!(super::hash(&body), super::digest(text));
}
