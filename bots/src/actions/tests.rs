use super::*;
use std::fs;

use serde_json::json;

const CONNECTORS: &str = r#"{
  "kuma": { "type": "kuma", "url": "http://kuma.lan:3001",
            "token": { "secret": "kuma-hook" }, "metrics_key": { "secret": "kuma-metrics" } }
}"#;

const CATALOG: &str = r#"[
  { "id": "docker.restart",
    "description": "Restart one container on a web server.",
    "runner": { "kind": "ssh-exec", "host": "{host}",
                "argv": ["docker", "restart", "{container}"] },
    "input": { "host": "host", "container": "container" },
    "hosts": ["web-*"],
    "effect": "change",
    "policy": { "default": "ask",
                "rules": [ { "when": { "container": "api" }, "policy": "auto" },
                           { "when": { "container": ["kuma", "db"] }, "policy": "never" } ] },
    "verify": { "probe": "kuma.monitor.status", "of": "case.subject",
                "first_after": "60s", "then": 3, "every": "3m" },
    "idempotent": true },
  { "id": "infra.apply-role",
    "runner": { "kind": "ansible", "repo": "infra", "playbook": "site.yml",
                "args": ["--limit", "{host}", "--tags", "{tags}"] },
    "input": { "host": "host", "tags": { "one_of": ["api", "web", "db"] } },
    "hosts": ["web-*"],
    "effect": "change",
    "policy": { "default": "ask" } },
  { "id": "ticket.note",
    "runner": { "kind": "ssh-exec", "host": "desk-1", "argv": ["note"] },
    "effect": "change",
    "policy": { "default": "auto" },
    "auto_when_tainted": true }
]"#;

fn load_catalog(catalog: &str) -> Result<BTreeMap<String, Action>> {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("connectors.json"), CONNECTORS).unwrap();
    fs::write(dir.path().join("actions.json"), catalog).unwrap();
    let connectors = crate::connectors::load(dir.path()).unwrap();
    load(dir.path(), &connectors)
}

fn catalog() -> BTreeMap<String, Action> {
    load_catalog(CATALOG).unwrap()
}

fn bot(actions: &[&str]) -> BotConfig {
    serde_json::from_value(json!({
        "name": "Sentinel", "purpose": "Watches uptime.",
        "backend": { "agent": "claude" }, "sandbox": { "kind": "container" },
        "reach": { "ssh": ["web-*"] }, "actions": actions, "priority": "urgent",
        "budgets": { "wake_minutes": 15, "wakes_per_hour": 12 }
    }))
    .unwrap()
}

#[test]
fn the_catalog_reads_each_runner_its_inputs_policy_and_verify() {
    let actions = catalog();
    let restart = &actions["docker.restart"];
    assert_eq!(restart.effect, Effect::Change);
    assert_eq!(restart.input["container"], Input::Container);
    assert_eq!(restart.default, Policy::Ask);
    assert_eq!(restart.rules.len(), 2);
    assert_eq!(restart.rules[1].when["container"], ["kuma", "db"]);
    assert!(restart.idempotent && !restart.auto_when_tainted);
    let verify = restart.verify.as_ref().unwrap();
    assert_eq!((verify.first_after, verify.then, verify.every), (60_000, 3, 180_000));
    let Runner::Ansible { repo, check_first, .. } = &actions["infra.apply-role"].runner else {
        panic!("apply-role runs ansible");
    };
    assert_eq!(repo, "infra");
    assert!(check_first, "an ansible runner checks first unless it says otherwise");
    assert!(load_catalog("[]").unwrap().is_empty());
}

#[test]
fn an_input_is_checked_and_resolved_into_the_argv_the_runner_executes() {
    let actions = catalog();
    let restart = actions["docker.restart"]
        .resolve(&json!({ "host": "web-1", "container": "api" }))
        .unwrap();
    assert_eq!(restart.host.as_deref(), Some("web-1"));
    assert_eq!(restart.argv, ["docker", "restart", "api"]);
    let apply = actions["infra.apply-role"]
        .resolve(&json!({ "host": "web-2", "tags": "api" }))
        .unwrap();
    assert_eq!(apply.host, None);
    assert_eq!(
        apply.argv,
        ["ansible-playbook", "site.yml", "--limit", "web-2", "--tags", "api"]
    );
    let note = actions["ticket.note"].resolve(&json!({})).unwrap();
    assert_eq!(note.host.as_deref(), Some("desk-1"));
    assert_eq!(note.argv, ["note"]);

    let restart = &actions["docker.restart"];
    for (input, says) in [
        (json!({ "host": "web-1" }), "needs input container"),
        (json!({ "host": "web-1", "container": "api", "force": "1" }), "takes no input \"force\""),
        (json!({ "host": "db-1", "container": "api" }), "is not a host this action's hosts"),
        (json!({ "host": "web-1:db-1", "container": "api" }), "is not a host name"),
        (json!({ "host": "web-1,db-1", "container": "api" }), "is not a host name"),
        (json!({ "host": "web-*", "container": "api" }), "is not a host name"),
        (json!({ "host": "web-1", "container": "--all" }), "would be read as a flag"),
        (json!({ "host": "web-1", "container": "API" }), "is not a container name"),
        (json!({ "host": "web-1", "container": 7 }), "is a string"),
        (json!(["web-1"]), "is an object of strings"),
    ] {
        let why = restart.resolve(&input).unwrap_err();
        assert!(why.contains(says), "{input}: {why}");
    }
    let why = actions["infra.apply-role"]
        .resolve(&json!({ "host": "web-2", "tags": "all" }))
        .unwrap_err();
    assert!(why.contains("is not one of api, web, db"), "{why}");
}

#[test]
fn a_bot_runs_only_listed_actions_and_a_tainted_case_turns_auto_into_ask() {
    let actions = catalog();
    let restart = &actions["docker.restart"];
    let input = |container: &str| {
        restart
            .resolve(&json!({ "host": "web-1", "container": container }))
            .unwrap()
    };
    let listed = bot(&["docker.restart", "ticket.note"]);

    let unlisted = decide(&bot(&[]), restart, &input("api"), false);
    assert_eq!(unlisted.policy, Policy::Never);
    assert!(unlisted.why.contains("does not list docker.restart"), "{}", unlisted.why);

    let by_default = decide(&listed, restart, &input("web"), false);
    assert_eq!(by_default.policy, Policy::Ask);
    assert!(by_default.why.contains("default"), "{}", by_default.why);
    let by_rule = decide(&listed, restart, &input("api"), false);
    assert_eq!(by_rule.policy, Policy::Auto);
    assert!(by_rule.why.contains("rule 1"), "{}", by_rule.why);
    assert_eq!(decide(&listed, restart, &input("db"), false).policy, Policy::Never);

    let tainted = decide(&listed, restart, &input("api"), true);
    assert_eq!(tainted.policy, Policy::Ask);
    assert!(tainted.why.contains("outside text"), "{}", tainted.why);
    assert_eq!(decide(&listed, restart, &input("db"), true).policy, Policy::Never);

    let note = &actions["ticket.note"];
    let resolved = note.resolve(&json!({})).unwrap();
    assert_eq!(decide(&listed, note, &resolved, true).policy, Policy::Auto);
}


/// The restart action of the catalog, with `patch` merged into it, object by object.
fn restart_with(patch: Value) -> Value {
    fn merge(into: &mut Value, patch: Value) {
        match (into, patch) {
            (Value::Object(into), Value::Object(patch)) => {
                for (key, value) in patch {
                    merge(into.entry(key).or_insert(Value::Null), value);
                }
            }
            (into, patch) => *into = patch,
        }
    }
    let mut action = json!({
        "id": "docker.restart",
        "runner": { "kind": "ssh-exec", "host": "{host}",
                    "argv": ["docker", "restart", "{container}"] },
        "input": { "host": "host", "container": "container" },
        "hosts": ["web-*"],
        "effect": "change",
        "policy": { "default": "ask" }
    });
    merge(&mut action, patch);
    action
}

fn load_one(action: &Value) -> Result<BTreeMap<String, Action>> {
    load_catalog(&serde_json::to_string(&json!([action])).unwrap())
}

#[test]
fn a_catalog_that_could_run_more_than_it_says_is_refused() {
    let rules = |when: Value| {
        json!({ "policy": { "rules": [{ "when": when, "policy": "auto" }] } })
    };
    let verify = |patch: Value| {
        let mut verify = json!({ "probe": "kuma.monitor.status", "of": "case.subject",
                                 "first_after": "60s" });
        verify.as_object_mut().unwrap().extend(patch.as_object().unwrap().clone());
        json!({ "verify": verify })
    };
    for allowed in [
        json!({}),
        json!({ "effect": "irreversible" }),
        json!({ "hosts": ["*"] }),
        verify(json!({ "then": 3, "every": "3m" })),
    ] {
        let action = restart_with(allowed);
        assert!(load_one(&action).is_ok(), "{action}");
    }
    for (patch, says) in [
        (json!({ "polcy": "ask" }), "unknown field"),
        (json!({ "runner": { "shell": true } }), "unknown field"),
        (json!({ "runner": { "kind": "http" } }), "unknown variant"),
        (json!({ "id": "Docker Restart" }), "an id takes"),
        (json!({ "runner": { "argv": ["{container}", "restart"] } }), "always fixed"),
        (json!({ "runner": { "argv": ["docker", "restart", "{name}"] } }), "{name} names no input"),
        (json!({ "runner": { "argv": ["docker", "restart", "x{container}"] } }), "is no word"),
        (json!({ "runner": { "argv": ["docker", "ps"] } }), "input container is never used"),
        (json!({ "hosts": [] }), "needs hosts"),
        (json!({ "runner": { "host": "{container}" } }), "takes an input of type host"),
        (json!({ "input": { "container": "path" } }), "is no input type"),
        (json!({ "input": { "container": { "one_of": ["a b"] } } }), "is no plain word"),
        (rules(json!({ "image": "x" })), "which is no input"),
        (rules(json!({ "container": "-x" })), "would be read as a flag"),
        (rules(json!({})), "names no input"),
        (
            {
                let mut patch = rules(json!({ "container": "api" }));
                patch["effect"] = json!("irreversible");
                patch
            },
            "never runs by itself",
        ),
        (
            json!({ "effect": "outward", "auto_when_tainted": true }),
            "not for an outward or irreversible action",
        ),
        (verify(json!({ "probe": "web.monitor.status" })), "is no probe"),
        (verify(json!({ "then": 3 })), "needs every"),
        (verify(json!({ "of": "input.host" })), "reads the case's subject"),
        (verify(json!({ "first_after": "soon" })), "is no duration"),
    ] {
        let action = restart_with(patch);
        let error = format!("{:#}", load_one(&action).unwrap_err());
        assert!(error.contains(says), "{action}: {error}");
        assert!(error.contains("actions.json"), "{error}");
    }
    let twice = format!("[{0}, {0}]", restart_with(json!({})));
    assert!(format!("{:#}", load_catalog(&twice).unwrap_err()).contains("appears twice"));
}

#[test]
fn a_playbook_is_a_yaml_file_inside_the_repository() {
    for playbook in ["site.txt", "../site.yml", "/etc/site.yml", "{host}.yml"] {
        let named = format!(r#""playbook": {playbook:?}"#);
        let catalog = CATALOG.replace(r#""playbook": "site.yml""#, &named);
        let error = load_catalog(&catalog).unwrap_err().to_string();
        let says = "no .yml or .yaml path inside the repository";
        assert!(error.contains(says), "{playbook}: {error}");
    }
}

fn with_mailbox(catalog: Option<&str>) -> Result<BTreeMap<String, Action>> {
    let dir = tempfile::tempdir().unwrap();
    let mailbox = r#"{ "support": { "type": "mail", "imap": { "host": "imap.example.com" },
                     "user": "u", "password": { "secret": "p" },
                     "address": "support@example.com", "authserv_id": "mx.example.com" } }"#;
    fs::write(dir.path().join("connectors.json"), mailbox).unwrap();
    if let Some(catalog) = catalog {
        fs::write(dir.path().join("actions.json"), catalog).unwrap();
    }
    let connectors = crate::connectors::load(dir.path()).unwrap();
    load(dir.path(), &connectors)
}

#[test]
fn a_mailbox_brings_its_draft_action_which_actions_json_cannot_redeclare() {
    assert!(!catalog().contains_key(MAIL_DRAFT), "no mailbox, no mail.draft");
    let actions = with_mailbox(None).unwrap();
    let draft = &actions[MAIL_DRAFT];
    assert_eq!(draft.runner.kind(), "mail");
    assert_eq!((draft.effect, draft.default), (Effect::Change, Policy::Auto));
    assert!(draft.auto_when_tainted && draft.idempotent);
    assert!(draft.summary().contains("text free text"), "{}", draft.summary());
    // Phase 2's run: told that auto asks on a case with outside text unless the action says
    // otherwise, a bot took mail.draft for an action that asked, as its line did not say.
    assert!(
        draft.summary().contains("policy auto, on a case with outside text too"),
        "{}",
        draft.summary()
    );
    assert!(!actions[MAIL_SEND].summary().contains("outside text"));
    // A customer's case is tainted, and a draft still saves by itself: nothing leaves.
    let resolved = draft.resolve(&json!({ "text": "Dear Ann,\n\nIt is fixed.\n" })).unwrap();
    assert!(resolved.argv.is_empty() && resolved.host.is_none());
    let decided = decide(&bot(&[MAIL_DRAFT]), draft, &resolved, true);
    assert_eq!(decided.policy, Policy::Auto);

    let redeclared = r#"[ { "id": "mail.draft",
        "runner": { "kind": "ssh-exec", "host": "desk-1", "argv": ["note"] },
        "effect": "change", "policy": { "default": "auto" } } ]"#;
    let error = format!("{:#}", with_mailbox(Some(redeclared)).unwrap_err());
    assert!(error.contains("is the mail connector's own"), "{error}");
}

#[test]
fn a_mailbox_brings_its_send_action_which_always_asks_and_never_runs_twice_by_itself() {
    assert!(!catalog().contains_key(MAIL_SEND), "no mailbox, no mail.send");
    let actions = with_mailbox(None).unwrap();
    let send = &actions[MAIL_SEND];
    assert_eq!(send.runner, Runner::Mail { op: MailOp::Send });
    assert_eq!((send.effect, send.default), (Effect::Outward, Policy::Ask));
    assert!(!send.idempotent && !send.auto_when_tainted && send.rules.is_empty());
    let resolved = send.resolve(&json!({})).unwrap();
    assert!(resolved.input.is_empty() && resolved.argv.is_empty());
    for tainted in [false, true] {
        let decided = decide(&bot(&[MAIL_SEND]), send, &resolved, tainted);
        assert_eq!(decided.policy, Policy::Ask);
    }
    let error = send.resolve(&json!({ "to": "bob@elsewhere.example" })).unwrap_err();
    assert!(error.contains("takes no input \"to\""), "{error}");

    let redeclared = r#"[ { "id": "mail.send",
        "runner": { "kind": "ssh-exec", "host": "desk-1", "argv": ["sendmail"] },
        "effect": "outward", "policy": { "default": "auto" } } ]"#;
    let error = format!("{:#}", with_mailbox(Some(redeclared)).unwrap_err());
    assert!(error.contains("the mail connector's own"), "{error}");
}

#[test]
fn free_text_takes_lines_but_no_other_control_and_no_more_than_its_limit() {
    let actions = with_mailbox(None).unwrap();
    let draft = &actions[MAIL_DRAFT];
    let text = |value: &str| draft.resolve(&json!({ "text": value }));
    assert!(text("- a line starting with a dash\r\n\ttabbed").is_ok());
    assert!(text("bell \u{7}").unwrap_err().contains("control character"));
    assert!(text(" \n ").unwrap_err().contains("is empty"));
    assert!(text(&"a".repeat(TEXT_MAX)).is_ok());
    assert!(text(&"a".repeat(TEXT_MAX + 1)).unwrap_err().contains("longer than 32 KiB"));
}

fn with_freescout(catalog: Option<&str>) -> Result<BTreeMap<String, Action>> {
    let dir = tempfile::tempdir().unwrap();
    let freescout = r#"{ "freescout": { "type": "freescout", "url": "https://help.example.com",
                         "user": 7, "api_key": { "secret": "k" },
                         "webhook_secret": { "secret": "h" } } }"#;
    fs::write(dir.path().join("connectors.json"), freescout).unwrap();
    if let Some(catalog) = catalog {
        fs::write(dir.path().join("actions.json"), catalog).unwrap();
    }
    let connectors = crate::connectors::load(dir.path()).unwrap();
    load(dir.path(), &connectors)
}

#[test]
fn a_freescout_brings_a_note_that_runs_by_itself_and_a_reply_that_always_asks() {
    assert!(!catalog().contains_key(TICKET_REPLY), "no FreeScout, no ticket.reply");
    let declared = &catalog()[TICKET_NOTE];
    assert_eq!(declared.runner.kind(), "ssh-exec", "without a FreeScout, a catalog has its own");
    assert!(!with_mailbox(None).unwrap().contains_key(TICKET_NOTE), "a mailbox brings none");
    let actions = with_freescout(None).unwrap();
    assert!(!actions.contains_key(MAIL_DRAFT), "a FreeScout brings no mail action");
    let note = &actions[TICKET_NOTE];
    assert_eq!(note.runner, Runner::FreeScout { op: TicketOp::Note });
    assert_eq!(note.runner.kind(), "freescout");
    assert_eq!((note.effect, note.default), (Effect::Change, Policy::Auto));
    assert!(note.auto_when_tainted && note.idempotent);
    let resolved = note.resolve(&json!({ "text": "Checked the invoice run." })).unwrap();
    assert!(resolved.argv.is_empty() && resolved.host.is_none());
    assert_eq!(decide(&bot(&[TICKET_NOTE]), note, &resolved, true).policy, Policy::Auto);

    let reply = &actions[TICKET_REPLY];
    assert_eq!(reply.runner, Runner::FreeScout { op: TicketOp::Reply });
    assert_eq!((reply.effect, reply.default), (Effect::Outward, Policy::Ask));
    assert!(!reply.idempotent && !reply.auto_when_tainted && reply.rules.is_empty());
    let resolved = reply.resolve(&json!({ "text": "Dear Ann,\n\nIt is fixed." })).unwrap();
    for tainted in [false, true] {
        assert_eq!(decide(&bot(&[TICKET_REPLY]), reply, &resolved, tainted).policy, Policy::Ask);
    }
    let error = reply.resolve(&json!({ "text": "x", "ticket": 481 })).unwrap_err();
    assert!(error.contains("takes no input \"ticket\""), "{error}");

    let redeclared = r#"[ { "id": "ticket.reply",
        "runner": { "kind": "ssh-exec", "host": "desk-1", "argv": ["reply"] },
        "effect": "outward", "policy": { "default": "auto" } } ]"#;
    let error = format!("{:#}", with_freescout(Some(redeclared)).unwrap_err());
    assert!(error.contains("is the freescout connector's own"), "{error}");
}

#[test]
fn a_board_brings_board_file_for_its_repositories_with_a_title_of_one_line() {
    assert!(!catalog().contains_key(BOARD_FILE), "no board, no board.file");
    let dir = tempfile::tempdir().unwrap();
    let board = r#"{ "board": { "type": "board",
        "hosts": { "github": { "kind": "github", "token": { "secret": "board-github" } } },
        "repos": { "github/acme/portal": { "board": "https://github.com/orgs/acme/projects/1" },
                   "github/acme/infra": { "board": "https://github.com/orgs/acme/projects/1" } }
    } }"#;
    fs::write(dir.path().join("connectors.json"), board).unwrap();
    let connectors = crate::connectors::load(dir.path()).unwrap();
    let actions = load(dir.path(), &connectors).unwrap();
    let file = &actions[BOARD_FILE];
    assert_eq!(file.runner.kind(), "board");
    assert_eq!((file.effect, file.default), (Effect::Change, Policy::Auto));
    assert!(file.auto_when_tainted && file.idempotent);
    let summary = file.summary();
    assert!(summary.contains("repo one of github/acme/infra, github/acme/portal"), "{summary}");
    assert!(summary.contains("title one line") && summary.contains("text free text"));
    let input = |repo: &str, title: &str| {
        file.resolve(&json!({ "repo": repo, "title": title, "text": "What Ann saw." }))
    };
    let resolved = input("github/acme/portal", "- Invoice PDF: last year's VAT").unwrap();
    assert!(resolved.argv.is_empty() && resolved.host.is_none());
    let decided = decide(&bot(&[BOARD_FILE]), file, &resolved, true);
    assert_eq!(decided.policy, Policy::Auto, "a tainted case still files, in a private repo");
    assert!(input("github/acme/site", "t").unwrap_err().contains("is not one of"));
    assert!(input("github/acme/portal", "two\nlines").unwrap_err().contains("more than one line"));
    let long = "a".repeat(LINE_MAX + 1);
    assert!(input("github/acme/portal", &long).unwrap_err().contains("longer than 200"));
}
