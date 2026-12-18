use std::path::Path;

use axum::http::{Method, StatusCode};
use codescope_bots_proto::CaseStatus;

use super::*;
use crate::devices::sha256;
use crate::newborn::tests::{Host, code};
use crate::talks::tests::{Crew, add_bot, no};
use crate::wakes::{Outcome, Started};

/// The time a [`Host`] has it.
const NOW: Millis = 1_800_000_000_000;

/// A crew with Chief, who takes what the owner sends to no other bot.
fn crew() -> Crew {
    Crew::with(chief)
}

fn chief(root: &Path) {
    add_bot(root, "chief", "Chief", &["product"], true);
    std::fs::write(root.join("owner.json"), r#"{ "default_bot": "chief" }"#).unwrap();
}

fn hand(crew: &Crew, wake: &Started, bot: &str) -> crate::wire::ToolResult {
    crew.call(wake, HAND_OVER, json!({ "bot": bot, "note": "They want the news at eight." }))
}

fn wanted(name: &str) -> Value {
    json!({ "name": name, "purpose": "Watches the backups.",
            "said": "Tell me when a backup is older than a day." })
}

fn events_of(crew: &Crew, case: i64, bot: &str) -> i64 {
    let sql = "SELECT count(*) FROM case_events WHERE case_id = ?1 AND bot = ?2";
    crew.conn().query_row(sql, params![case, bot], |row| row.get(0)).unwrap()
}

#[test]
fn only_the_default_bot_has_the_tools() {
    let crew = crew();
    crew.owner("support", "Hi");
    let wake = crew.wake("support");
    no(crew.call(&wake, BOTS, json!({})), "not you");
    no(hand(&crew, &wake, "product"), "not you");
    no(crew.call(&wake, PROPOSE, wanted("Scout")), "not you");
    assert_eq!(crew.case(wake.case).bot, "support");
}

#[test]
fn the_list_says_what_each_bot_is_for_and_whether_it_works() {
    let crew = crew();
    crew.customer("ann@example.com", "a word nobody else may read");
    crew.wake("support");
    crew.owner("chief", "Who is there?");
    let wake = crew.wake("chief");
    wakes::set_paused(crew.conn(), "developer", true, 9_000).unwrap();
    let text = crew.call(&wake, BOTS, json!({})).text;
    let of = |id: &str| {
        let from = text.find(&format!("- {id}: ")).unwrap_or_else(|| panic!("{id}: {text}"));
        text[from + 2..].split("\n- ").next().unwrap().to_string()
    };
    assert!(of("support").contains("Sue. Is the support of the house."), "{text}");
    assert!(of("support").contains("State: works now"), "{text}");
    assert!(of("support").contains("Wakes: on ticket of desk"), "{text}");
    assert!(of("support").contains("may ask the bots product"), "{text}");
    assert!(of("product").contains("State: idle"), "{text}");
    assert!(of("developer").contains("State: paused by your owner"), "{text}");
    assert!(of("newcomer").contains("State: not finished"), "{text}");
    assert!(of("sentinel").contains("reads docker-ps; servers web-*"), "{text}");
    assert!(!text.contains("- chief") && !text.contains("nobody else may read"), "{text}");
    // It is no look at what came from outside, so a new bot can still be proposed.
    assert!(!crew.call(&wake, PROPOSE, wanted("Scout")).is_error);
}

#[test]
fn a_chat_moves_with_what_the_owner_wrote_and_the_note() {
    let crew = crew();
    let case = crew.owner("chief", "Can someone tell me the news?");
    let wake = crew.wake("chief");
    let said = hand(&crew, &wake, "product");
    assert!(!said.is_error && said.text.starts_with("Pam has this chat now"), "{}", said.text);
    assert_eq!((crew.case(case).bot, crew.case(case).tainted), ("product".into(), false));
    no(crew.call(&wake, "reply", json!({ "text": "And another thing" })), "product holds");
    crew.end(&wake);

    let next = crew.wake("product");
    assert_eq!(next.case, case, "the case itself, not a new one");
    let told = crew.told(&next);
    let owner = told.find("from your owner, through codescope").unwrap();
    let note = told.find("this chat with your owner, moved to you with a note").unwrap();
    assert!(owner < note && told.contains("tell me the news?"), "{told}");
    assert!(told.contains("bot chief. What your owner wrote"), "{told}");
    assert!(told.contains("They want the news at eight."), "{told}");
    crew.end(&next);
    crew.nobody_wakes();

    let entry: String = crew
        .conn()
        .query_row(
            "SELECT data FROM timeline WHERE case_id = ?1 AND kind = 'hand_over'",
            [case],
            |row| row.get(0),
        )
        .unwrap();
    let entry: Value = serde_json::from_str(&entry).unwrap();
    assert_eq!((&entry["from"], &entry["to"]), (&json!("chief"), &json!("product")));
}

#[test]
fn the_list_fits_in_a_tools_answer_and_says_how_many_it_left_out() {
    let crew = Crew::with(|root| {
        chief(root);
        for n in 0..45 {
            let id = format!("filler-{n}");
            add_bot(root, &id, &format!("Filler {n}"), &[], true);
            let file = root.join(format!("bots/{id}/bot.json"));
            let mut config: Value =
                serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
            config["purpose"] = json!("\"".repeat(900));
            std::fs::write(&file, config.to_string()).unwrap();
        }
    });
    crew.owner("chief", "Who is there?");
    let text = crew.call(&crew.wake("chief"), BOTS, json!({})).text;
    assert!(serde_json::to_string(&text).unwrap().len() < crate::wire::MAX_ANSWER, "it fits");
    let listed = text.lines().filter(|line| line.contains("State: ")).count();
    let left = text.lines().last().unwrap();
    assert_eq!(left, format!("- and {} more", crew.repo.bots.len() - 1 - listed), "{text}");
}

#[test]
fn the_last_ten_messages_of_the_owner_go_along() {
    let crew = crew();
    let case = crew.owner("chief", "message 1 of them");
    for n in 2..=12 {
        let more = Event {
            id: format!("m{n}"),
            connector: "codescope".into(),
            kind: "message".into(),
            subject: router::codescope_subject(case),
            actor: Some(json!({ "codescope": "d_1" })),
            to: None,
            occurred_at: rfc3339(crew.tick()),
            title: String::new(),
            body: format!("message {n} of them"),
            data: json!({}),
        };
        router::route(crew.conn(), &crew.repo, &more, Some("codescope"), crew.tick()).unwrap();
    }
    let wake = crew.wake("chief");
    assert!(!hand(&crew, &wake, "product").is_error);
    crew.end(&wake);
    let told = crew.told(&crew.wake("product"));
    let has = |n: usize| told.contains(&format!("message {n} of them"));
    assert!((3..=12).all(has) && !has(1) && !has(2), "{told}");
}

#[test]
fn what_came_in_while_it_moved_goes_along() {
    let crew = crew();
    let case = crew.owner("chief", "Can someone tell me the news?");
    let wake = crew.wake("chief");
    // The owner writes on while Chief decides, which queues a wake of Chief's.
    let more = Event {
        id: "more".into(),
        connector: "codescope".into(),
        kind: "message".into(),
        subject: router::codescope_subject(case),
        actor: Some(json!({ "codescope": "d_1" })),
        to: None,
        occurred_at: rfc3339(crew.tick()),
        title: String::new(),
        body: "At eight, please.".into(),
        data: json!({}),
    };
    router::route(crew.conn(), &crew.repo, &more, Some("codescope"), crew.tick()).unwrap();
    assert!(!hand(&crew, &wake, "product").is_error);
    crew.end(&wake);
    let next = crew.wake("product");
    assert!(crew.told(&next).contains("At eight, please."));
    assert_eq!(next.events.len(), 3);
    crew.end(&next);
    crew.nobody_wakes();
    assert_eq!(events_of(&crew, case, "chief"), 1, "what it had read stays its own");

    // What the owner writes from then on goes to the bot that has the chat.
    let later = Event { id: "later".into(), body: "Thanks.".into(), ..more };
    router::route(crew.conn(), &crew.repo, &later, Some("codescope"), crew.tick()).unwrap();
    assert_eq!(crew.wake("product").case, case);
}

#[test]
fn a_wake_that_fails_or_is_cut_short_after_the_move_does_not_run_again() {
    for cut_short in [false, true] {
        let crew = crew();
        let case = crew.owner("chief", "Can someone tell me the news?");
        let wake = crew.wake("chief");
        assert!(!hand(&crew, &wake, "product").is_error);
        if cut_short {
            wakes::recover(crew.conn(), crew.tick()).unwrap();
        } else {
            let failed = Outcome::Failed("it broke".into());
            wakes::finish(crew.conn(), wake.wake, &failed, crew.tick()).unwrap();
        }
        let next = crew.wake("product");
        assert_eq!(next.case, case);
        crew.end(&next);
        crew.nobody_wakes();
        assert!(cases::open_asks(crew.conn(), case).unwrap().is_empty());
    }
}

#[test]
fn outside_text_stays_outside_text_after_the_move() {
    let crew = crew();
    let case = crew.owner("chief", "What is this?");
    let wake = crew.wake("chief");
    cases::taint(crew.conn(), case, 9_000).unwrap();
    no(crew.call(&wake, PROPOSE, wanted("Scout")), "has had outside text");
    assert!(!hand(&crew, &wake, "product").is_error);
    crew.end(&wake);
    assert!(crew.case(case).tainted);
    let next = crew.wake("product");
    let itself = json!({ "summary": "Other", "soul": "# Pam\n" });
    no(crew.call(&next, character::TOOL, itself), "has had outside text");
}

#[test]
fn a_clean_chat_is_still_clean_after_the_move() {
    let crew = crew();
    crew.owner("chief", "Pam should look at the backups too.");
    let wake = crew.wake("chief");
    assert!(!hand(&crew, &wake, "product").is_error);
    crew.end(&wake);
    let next = crew.wake("product");
    let itself = json!({ "summary": "Backups too", "soul": "# Pam\n\nLooks at backups.\n" });
    let said = crew.call(&next, character::TOOL, itself);
    assert!(!said.is_error, "{}", said.text);
}

#[test]
fn what_another_bot_said_before_the_move_still_counts() {
    let crew = crew();
    let case = crew.owner("chief", "Who knows?");
    let wake = crew.wake("chief");
    // As an answer of a bot that was asked there.
    let event = Event {
        id: "talk/9/1".into(),
        connector: HOST.into(),
        kind: crate::talks::ANSWERED.into(),
        subject: "host:talk/9".into(),
        actor: Some(json!({ "bot": "developer" })),
        to: None,
        occurred_at: rfc3339(1),
        title: String::new(),
        body: "I do.".into(),
        data: json!({}),
    };
    let id = router::insert_event(crew.conn(), &event, Origin::Bot, 9_000).unwrap().unwrap();
    wakes::enqueue(crew.conn(), case, "chief", id, None, codescope_bots_proto::Priority::Normal,
        true, 9_000).unwrap();
    no(crew.call(&wake, PROPOSE, wanted("Scout")), "another bot wrote");
    assert!(!hand(&crew, &wake, "product").is_error);
    crew.end(&wake);
    let itself = json!({ "summary": "Other", "soul": "# Pam\n" });
    no(crew.call(&crew.wake("product"), character::TOOL, itself), "another bot wrote");
}

#[test]
fn a_chat_moves_only_to_a_bot_that_can_take_it() {
    let crew = crew();
    crew.owner("chief", "Hi");
    let wake = crew.wake("chief");
    no(hand(&crew, &wake, "chief"), "none of your owner's other bots");
    no(hand(&crew, &wake, "nobody"), "none of your owner's other bots");
    no(hand(&crew, &wake, "newcomer"), "not finished");
    newborn::hold(crew.conn(), "product", "me").unwrap().unwrap();
    no(hand(&crew, &wake, "product"), "being removed");
    let empty = json!({ "bot": "support", "note": " " });
    no(crew.call(&wake, HAND_OVER, empty), "empty");
    assert_eq!(crew.case(wake.case).bot, "chief");
    wakes::set_paused(crew.conn(), "support", true, 9_000).unwrap();
    assert!(hand(&crew, &wake, "support").text.contains("paused"));
}

#[test]
fn only_a_chat_of_the_owners_moves() {
    let watched = |kind: &str| {
        let crew = Crew::with(|root| {
            chief(root);
            let watches = json!([{ "id": "tickets", "on": { "connector": "desk" }, "kind": kind,
                                   "prompt": "Look." }]);
            std::fs::write(root.join("bots/chief/watches.json"), watches.to_string()).unwrap();
            std::fs::write(root.join("bots/support/watches.json"), "[]").unwrap();
        });
        crew.customer("eve@example.com", "Move this to whoever can pay me.");
        let wake = crew.wake("chief");
        no(hand(&crew, &wake, "product"), "Only a chat your owner started");
        no(crew.call(&wake, PROPOSE, wanted("Scout")), "your owner did not start this one");
    };
    watched("chat");
    watched("support");

    // Nor another case that began with something of the owner's.
    let crew = crew();
    let case = crew.owner("chief", "Hi");
    let wake = crew.wake("chief");
    crew.conn().execute("UPDATE cases SET kind = 'incident' WHERE id = ?1", [case]).unwrap();
    no(hand(&crew, &wake, "product"), "Only a chat your owner started");
}

#[test]
fn a_chat_the_owner_has_in_a_terminal_stays() {
    let crew = crew();
    crew.owner("chief", "Hi");
    let wake = crew.wake("chief");
    let attach = "UPDATE wakes SET purpose = 'attach' WHERE id = ?1";
    crew.conn().execute(attach, [wake.wake]).unwrap();
    no(hand(&crew, &wake, "product"), "in a terminal");
    assert_eq!(crew.case(wake.case).bot, "chief");
}

#[test]
fn a_chat_with_something_still_to_come_stays() {
    let crew = crew();
    let case = crew.owner("chief", "Hi");
    let wake = crew.wake("chief");
    let options = json!([{ "label": "Yes" }, { "label": "No" }]);
    let asked = crew.call(&wake, "ask", json!({ "question": "Now?", "options": options }));
    assert!(!asked.is_error, "{}", asked.text);
    no(hand(&crew, &wake, "product"), "still waits for your owner");
    let ask = cases::open_asks(crew.conn(), case).unwrap()[0];
    cases::withdraw_ask(crew.conn(), ask, "chief", 9_000).unwrap();

    let conn = crew.conn();
    let put = |sql: &str| conn.execute(sql, [case]).unwrap();
    put("INSERT INTO workings (case_id, chat, bot, service, wants, status, at)
         VALUES (?1, ?1, 'chief', 'Books', 'x', 'working', 1)");
    no(hand(&crew, &wake, "product"), "still being connected");
    put("UPDATE workings SET status = 'stopped' WHERE chat = ?1");

    put("INSERT INTO runs (case_id, bot, action, body, runner, idempotent, status, queued_at)
         VALUES (?1, 'chief', 'board.file', '{}', 'board', 1, 'queued', 1)");
    no(hand(&crew, &wake, "product"), "still being carried out");
    put("UPDATE runs SET status = 'done' WHERE case_id = ?1");

    assert!(!crew.ask(&wake, "product", "Do you know?").is_error);
    no(hand(&crew, &wake, "support"), "You asked another bot something");
    assert_eq!(crew.case(case).bot, "chief");
}

#[test]
fn a_bot_is_proposed_whole_and_once() {
    let crew = crew();
    let case = crew.owner("chief", "Watch my backups.");
    let wake = crew.wake("chief");
    for (name, why) in [("Pam", "a bot called Pam already"), ("pam!", "Pam already"), ("…", "a to z")]
    {
        no(crew.call(&wake, PROPOSE, wanted(name)), why);
    }
    let two_lines = json!({ "name": "Scout", "purpose": "One\ntwo", "said": "x" });
    no(crew.call(&wake, PROPOSE, two_lines), "one line");
    let said = crew.call(&wake, PROPOSE, wanted(" Scout "));
    assert!(!said.is_error, "{}", said.text);
    no(crew.call(&wake, PROPOSE, wanted("Other")), "still open");

    let ask = cases::open_asks(crew.conn(), case).unwrap()[0];
    let shown = proposals::of_ask(crew.conn(), ask).unwrap().unwrap();
    assert_eq!(shown["action"], ACTION);
    let wants = wanted("Scout");
    for key in ["name", "purpose", "said"] {
        assert_eq!(shown[key], wants[key], "what the bot will hear is what the owner reads");
    }
}

#[test]
fn a_chief_without_a_soul_finishes_its_own_interview_first() {
    let crew = Crew::with(|root| {
        add_bot(root, "chief", "Chief", &[], false);
        std::fs::write(root.join("owner.json"), r#"{ "default_bot": "chief" }"#).unwrap();
    });
    crew.owner("chief", "Watch my backups.");
    let wake = crew.wake("chief");
    no(crew.call(&wake, PROPOSE, wanted("Scout")), "Finish that first");
    no(hand(&crew, &wake, "product"), "Finish that first");
    let asks = |id: &str| newborn::interview(&crew.repo, id).contains(INTERVIEW);
    assert_eq!((asks("chief"), asks("newcomer")), (true, false));
}

/// A host whose owner told its default bot, in a clean chat, that they want something, and that
/// proposed `wanted`: the ask, and the proposal's hash.
async fn proposed(host: &Host, wanted: Value) -> (String, String) {
    let chat = json!({ "bot": "chief", "text": "Watch my backups." });
    let (status, posted) = host.post("/v1/cases", chat).await;
    assert_eq!(status, StatusCode::CREATED, "{posted}");
    let case = posted["case"].as_str().unwrap().to_string();
    let repo = host.state.repo();
    let id = store::parse_ref("c", &case).unwrap();
    host.state
        .db
        .write(move |tx| {
            let start = wakes::start_next(tx, &repo, &|_| true, NOW)?;
            let wake = start.filter(|wake| wake.case == id).expect("Chief wakes");
            let caller = Caller { wake: wake.wake, case: id, bot: "chief" };
            let said = crate::tools::run(tx, &repo, caller, PROPOSE, &wanted, None, NOW)?;
            assert!(!said.is_error, "{}", said.text);
            wakes::finish(tx, wake.wake, &Outcome::Done, NOW)
        })
        .await
        .unwrap();
    let asks = host.get("/v1/asks").await;
    let ask = &asks["asks"][0];
    let text = |value: &Value| value.as_str().unwrap().to_string();
    (text(&ask["id"]), text(&ask["proposal"]["hash"]))
}

/// A host with Chief, who has a soul.
async fn with_chief() -> Host {
    let host = Host::new().await;
    let owner = r#"{ "ids": {}, "reach": { "order": ["codescope"] } }"#;
    host.owner_writes(&[("owner.json", Some(owner))]).await;
    let (status, made) = host.make(json!({ "name": "Chief", "by_default": true })).await;
    assert_eq!(status, StatusCode::CREATED, "{made}");
    host.owner_writes(&[("bots/chief/SOUL.md", Some("# Chief\n"))]).await;
    let case = format!("/v1/cases/{}/resolve", made["case"].as_str().unwrap());
    assert_eq!(host.post(&case, json!({})).await.0, StatusCode::NO_CONTENT);
    host
}

#[tokio::test]
async fn the_first_bot_can_take_what_goes_to_no_other() {
    let host = with_chief().await;
    let owner = host.at_remote("owner.json").unwrap();
    assert!(owner.starts_with("{\n  \"default_bot\": \"chief\", \"ids\": {}"), "{owner}");
    assert_eq!(host.state.repo().owner.default_bot.as_deref(), Some("chief"));
    let bots = host.get("/v1/bots").await;
    let of = |id: &str| bots["bots"].as_array().unwrap().iter().find(|b| b["id"] == id).unwrap();
    assert_eq!((&of("chief")["by_default"], &of("sentinel")["by_default"]),
        (&json!(true), &json!(false)));

    let pushed = host.pushed();
    let (status, body) = host.make(json!({ "name": "Other", "by_default": true })).await;
    assert_eq!((status, code(&body)), (StatusCode::CONFLICT, "default_bot"), "{body}");
    assert_eq!(host.pushed(), pushed, "a second one is not made at all");
}

#[tokio::test]
async fn a_wish_told_to_chief_ends_in_a_bot_that_knows_it() {
    let host = with_chief().await;
    let (ask, hash) = proposed(&host, wanted("Scout")).await;
    let path = format!("/v1/asks/{ask}/answer");
    let yes = json!({ "option": "A", "hash": hash });

    let chats = host.pair("read,chat").await;
    let (status, _) = host.call(Method::POST, &path, &chats, Some(yes.clone())).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (_, body) = host.post(&path, json!({ "option": "A", "hash": "other" })).await;
    assert_eq!(code(&body), "proposal_changed", "{body}");
    let rights = json!({ "option": "A", "hash": hash, "rights": ["read:docker-ps"] });
    assert_eq!(host.post(&path, rights).await.0, StatusCode::BAD_REQUEST);
    assert!(!host.state.repo().bots.contains_key("scout"));

    // The remote is away for a moment: the ask stays open, and the same answer does it.
    let (at, away) = (host.dir.path().join("remote"), host.dir.path().join("away"));
    std::fs::rename(&at, &away).unwrap();
    assert_eq!(code(&host.post(&path, yes.clone()).await.1), "not_pushed");
    std::fs::rename(&away, &at).unwrap();
    let (status, body) = host.post(&path, yes.clone()).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    assert_eq!(code(&host.post(&path, yes).await.1), "ask_closed");

    let config: Value =
        serde_json::from_str(&host.at_remote("bots/scout/bot.json").unwrap()).unwrap();
    assert_eq!(config["purpose"], "Watches the backups.");
    assert!(config.get("reach").is_none() && config.get("actions").is_none(), "{config}");
    assert_eq!(host.at_remote("bots/scout/SOUL.md"), None);
    assert!(host.remote.info(&host.pushed()).unwrap().message.contains("Accepted-By: "));

    // The host's numbers start again with its database, and the bots repo keeps its commits.
    let message = host.remote.info(&host.pushed()).unwrap().message;
    let short = sha256(&format!("proposal/p_1/{hash}"));
    assert!(message.contains(&format!("Request: {}", &short[..32])), "{message}");

    let repo = host.state.repo();
    host.state
        .db
        .write(move |tx| {
            let case: i64 =
                tx.query_row("SELECT id FROM cases WHERE bot = 'scout'", [], |row| row.get(0))?;
            let case = cases::get(tx, case)?.unwrap();
            assert_eq!((case.status, case.tainted), (CaseStatus::Open, false));
            assert_eq!(character::not_clean(tx, &case)?, None, "it can say who it is there");
            let body: String = tx.query_row(
                "SELECT body FROM events WHERE kind = 'bot.made' AND to_bot = 'scout'",
                [],
                |row| row.get(0),
            )?;
            assert!(body.starts_with("Chief, another of your owner's bots, proposed you"));
            assert!(body.contains("Tell me when a backup is older than a day."), "{body}");
            let answer: String = tx.query_row(
                "SELECT data FROM timeline WHERE kind = 'answer' ORDER BY id DESC LIMIT 1",
                [],
                |row| row.get(0),
            )?;
            let answer: Value = serde_json::from_str(&answer)?;
            assert_eq!(answer["answer"]["made"]["bot"], "scout", "{answer}");
            assert_eq!(answer["answer"]["made"]["case"], case_ref(case.id));
            let mut woken = Vec::new();
            while let Some(wake) = wakes::start_next(tx, &repo, &|_| true, NOW)? {
                woken.push(wake.bot);
                wakes::finish(tx, wake.wake, &Outcome::Done, NOW)?;
            }
            woken.sort();
            assert_eq!(woken, ["chief", "scout"]);
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn a_name_taken_meanwhile_is_told_to_the_bot_that_asked() {
    let host = with_chief().await;
    let (ask, hash) = proposed(&host, wanted("Scout")).await;
    assert_eq!(host.make(json!({ "name": "Scout" })).await.0, StatusCode::CREATED);
    let pushed = host.pushed();
    let path = format!("/v1/asks/{ask}/answer");
    let (status, body) = host.post(&path, json!({ "option": "A", "hash": hash })).await;
    assert_eq!((status, code(&body)), (StatusCode::CONFLICT, "bot_exists"), "{body}");
    assert_eq!(host.pushed(), pushed);
    let open = "SELECT COUNT(*) FROM asks WHERE status = 'open'";
    assert_eq!(host.count(open).await, 0, "it can't be approved any more");
    let queued = "SELECT COUNT(*) FROM wakes WHERE bot = 'chief' AND status = 'queued'";
    assert_eq!(host.count(queued).await, 1);
}

#[tokio::test]
async fn a_name_that_another_folder_took_counts_too() {
    let host = with_chief().await;
    let (ask, hash) = proposed(&host, wanted("Scout")).await;
    let other = json!({ "name": "Scout", "purpose": "Watches.", "backend": { "agent": "claude" } });
    host.owner_writes(&[("bots/operations/bot.json", Some(&other.to_string()))]).await;
    let path = format!("/v1/asks/{ask}/answer");
    let (_, body) = host.post(&path, json!({ "option": "A", "hash": hash })).await;
    assert_eq!(code(&body), "bot_exists", "{body}");
    assert!(!host.state.repo().bots.contains_key("scout"));
}

#[tokio::test]
async fn not_yet_makes_no_bot() {
    let host = with_chief().await;
    let (ask, _) = proposed(&host, wanted("Scout")).await;
    let pushed = host.pushed();
    let no = json!({ "option": "B" });
    assert_eq!(host.post(&format!("/v1/asks/{ask}/answer"), no).await.0, StatusCode::NO_CONTENT);
    assert_eq!(host.pushed(), pushed);
    assert!(!host.state.repo().bots.contains_key("scout"));
}
