use serde_json::{Value, json};

use super::*;
use crate::freescout::tests::{Host, conversation};

const SUBJECT: &str = "\"Invoice 2026-118 shows last month's hours\"";

async fn opened(host: &Host) -> i64 {
    host.fake.hold(conversation());
    host.hooked("convo.created", &crate::freescout::tests::opened()).await;
    let cases = host.rows("SELECT id || ' ' || kind FROM cases WHERE bot = 'sentinel'").await;
    assert_eq!(cases.len(), 1, "{cases:?}");
    assert!(cases[0].ends_with(" support"), "{cases:?}");
    cases[0].split(' ').next().unwrap().parse().unwrap()
}

async fn posting_of(
    host: &Host,
    case: i64,
    op: TicketOp,
    text: &str,
) -> std::result::Result<Posting, String> {
    let (repo, text) = (host.state.repo(), text.to_string());
    host.state.db.read(move |conn| posting(conn, &repo, case, op, &text)).await.unwrap()
}

async fn approved(host: &Host, case: i64, text: &str) -> Posting {
    posting_of(host, case, TicketOp::Reply, text).await.unwrap()
}

fn started(case: i64, action: &str, text: &str, ticket: Option<&Posting>) -> Started {
    let mut body = json!({ "action": action, "input": { "text": text }, "argv": [] });
    if let Some(ticket) = ticket {
        body["ticket"] = serde_json::to_value(ticket).unwrap();
    }
    Started {
        id: 1,
        case,
        body,
        runner: "freescout".into(),
        kind: "action".into(),
    }
}

async fn ran(host: &Host, started: Started) -> Ran {
    let hands = TicketHands {
        state: host.state.clone(),
        secrets: host.secrets.clone(),
    };
    hands.run(started).await
}

fn posted(host: &Host) -> Vec<Value> {
    host.fake.with(|served| served.posted.clone())
}

#[tokio::test]
async fn a_note_goes_on_the_cases_conversation_as_the_hosts_user_and_only_once() {
    let host = Host::new().await;
    let case = opened(&host).await;
    let text = "Checked the run.\nIt <b>billed</b> November.\n\nThe fix is in.";
    let first = ran(&host, started(case, TICKET_NOTE, text, None)).await;
    assert_eq!(first.exit_code, Some(0), "{first:?}");
    let said = format!("Posted the note on conversation #1017 ({SUBJECT}) as thread 903.");
    assert_eq!(first.output, said);
    let html =
        "<p>Checked the run.<br>It &lt;b&gt;billed&lt;/b&gt; November.</p><p>The fix is in.</p>";
    assert_eq!(posted(&host), [json!({ "type": "note", "text": html, "user": 7 })]);
    let calls: Vec<String> = host.fake.with(|served| {
        served.heard.iter().map(|(call, key)| format!("{call} {}", key.as_deref().unwrap_or("-")))
            .collect()
    });
    let read = "GET /api/conversations/481?embed=threads api-key-1";
    assert_eq!(calls, [read, "POST /api/conversations/481/threads api-key-1"]);

    let again = ran(&host, started(case, TICKET_NOTE, text, None)).await;
    assert_eq!(again.exit_code, Some(0), "{again:?}");
    let there = format!(
        "The same note is on conversation #1017 ({SUBJECT}) already, as thread 903; it was not \
         posted again."
    );
    assert_eq!(again.output, there);
    assert_eq!(posted(&host).len(), 1, "a retried note is not posted twice");
}

#[tokio::test]
async fn a_reply_posts_the_approved_text_for_the_customer_and_never_a_second_time() {
    let host = Host::new().await;
    let case = opened(&host).await;
    let text = "Dear Ann,\n\nThe corrected invoice is attached.";
    let ticket = approved(&host, case, text).await;
    assert_eq!(ticket.to.as_deref(), Some("ann@customer.example"));
    let named = (ticket.number, ticket.conversation, ticket.kind.as_str());
    assert_eq!(named, (Some(1017), 481, "reply"));
    assert_eq!(ticket.subject.as_deref(), Some("Invoice 2026-118 shows last month's hours"));

    let sent = ran(&host, started(case, TICKET_REPLY, "other text", Some(&ticket))).await;
    assert_eq!(sent.exit_code, Some(0), "{sent:?}");
    assert!(sent.output.starts_with("Posted the reply to ann@customer.example on conversation \
                                     #1017"), "{}", sent.output);
    assert!(sent.output.ends_with("as thread 903. FreeScout mails it to the customer."));
    let html = "<p>Dear Ann,</p><p>The corrected invoice is attached.</p>";
    let sent = json!({ "type": "message", "text": html, "user": 7, "cc": [], "bcc": [] });
    assert_eq!(posted(&host), [sent], "the approved text, not the input beside it");

    let twice = ran(&host, started(case, TICKET_REPLY, text, Some(&ticket))).await;
    assert!(twice.stale, "{twice:?}");
    let error = twice.error.unwrap();
    assert!(error.contains("the same reply is on conversation #1017"), "{error}");
    assert!(error.contains("as thread 903; it was not posted again"), "{error}");
    assert_eq!(posted(&host).len(), 1);
}

#[tokio::test]
async fn a_reply_runs_only_as_approved_and_only_on_the_approved_conversation() {
    let host = Host::new().await;
    let case = opened(&host).await;
    let bare = ran(&host, started(case, TICKET_REPLY, "Dear Ann,", None)).await;
    assert!(bare.error.unwrap().contains("runs only as the owner approved it"));
    let mut elsewhere = approved(&host, case, "Dear Ann,").await;
    elsewhere.conversation = 999;
    elsewhere.number = Some(2000);
    let moved = ran(&host, started(case, TICKET_REPLY, "Dear Ann,", Some(&elsewhere))).await;
    assert!(moved.stale, "{moved:?}");
    let error = moved.error.unwrap();
    assert!(error.contains("is #1017 now, not the approved #2000"), "{error}");
    assert!(posted(&host).is_empty() && host.fake.with(|served| served.heard.is_empty()));
}

#[tokio::test]
async fn what_freescout_refuses_posts_nothing_and_a_server_error_leaves_a_reply_unknown() {
    let host = Host::new().await;
    let case = opened(&host).await;
    host.fake.with(|served| served.post_status = Some(422));
    let note = ran(&host, started(case, TICKET_NOTE, "A note.", None)).await;
    let error = note.error.clone().unwrap();
    assert!(error.contains("answers 422") && error.ends_with("; nothing was posted"), "{error}");
    assert!(!note.uncertain && note.exit_code.is_none());

    host.fake.with(|served| served.post_status = Some(500));
    let ticket = approved(&host, case, "Dear Ann, it is fixed.").await;
    let reply = ran(&host, started(case, TICKET_REPLY, "", Some(&ticket))).await;
    assert!(reply.uncertain, "{reply:?}");
    let error = reply.error.unwrap();
    assert!(error.starts_with("FreeScout at http://127.0.0.1:"), "{error}");
    assert!(error.contains("answers 500") && error.ends_with("after the request went out"));
    host.fake.with(|served| served.post_status = None);
    let again = ran(&host, started(case, TICKET_REPLY, "", Some(&ticket))).await;
    assert!(again.stale, "it did go out, so it is not posted again: {again:?}");

    host.fake.with(|served| served.post_status = Some(500));
    let unsure = ran(&host, started(case, TICKET_NOTE, "Another note.", None)).await;
    assert!(!unsure.uncertain, "{unsure:?}");
    assert!(unsure.error.unwrap().contains("posts it only if it was not"));
}

#[tokio::test]
async fn a_case_without_a_conversation_or_a_freescout_that_cannot_be_read_posts_nothing() {
    let host = Host::new().await;
    let none = ran(&host, started(1, TICKET_NOTE, "A note.", None)).await;
    assert_eq!(none.error.as_deref(), Some("this case has no FreeScout conversation"));
    let case = opened(&host).await;
    host.fake.with(|served| served.status = Some(404));
    let lost = ran(&host, started(case, TICKET_NOTE, "A note.", None)).await;
    let error = lost.error.unwrap();
    assert!(error.starts_with("reading conversation #1017"), "{error}");
    assert!(error.contains("answers 404: the conversation is not there, deleted or merged"));
    assert!(error.contains("API & Webhooks module is off"), "{error}");
    assert!(posted(&host).is_empty());
}

#[tokio::test]
async fn a_conversation_read_without_its_threads_or_as_another_posts_nothing() {
    let host = Host::new().await;
    let case = opened(&host).await;
    let mut bare = conversation();
    bare.as_object_mut().unwrap().remove("_embedded");
    host.fake.hold(bare);
    let note = ran(&host, started(case, TICKET_NOTE, "A note.", None)).await;
    let error = note.error.unwrap();
    assert!(error.ends_with("its answer holds no threads; nothing was posted"), "{error}");
    assert!(posted(&host).is_empty());
    let other = freescout::posted_before(&conversation(), 999, 7, "note", "A note.");
    assert_eq!(other, Err("its answer is another conversation than 999".to_string()));
}

#[tokio::test]
async fn a_reply_goes_only_where_it_was_approved_to_go() {
    let host = Host::new().await;
    let case = opened(&host).await;
    let mut copied = conversation();
    copied["cc"] = json!(["carol@customer.example"]);
    host.hooked("convo.customer.reply.created", &copied).await;
    let ticket = approved(&host, case, "Dear Ann, it is fixed.").await;
    assert_eq!((ticket.cc.as_slice(), ticket.bcc.len()), (["carol@customer.example".into()]
                                                              .as_slice(), 0));

    let mut moved = copied.clone();
    moved["customer"]["email"] = json!("bob@other.example");
    host.fake.hold(moved);
    let sent = ran(&host, started(case, TICKET_REPLY, "", Some(&ticket))).await;
    assert!(sent.stale, "{sent:?}");
    let error = sent.error.unwrap();
    let wanted = "goes to bob@other.example now, not the approved ann@customer.example; nothing";
    assert!(error.contains(wanted), "{error}");

    host.fake.hold(conversation());
    let sent = ran(&host, started(case, TICKET_REPLY, "", Some(&ticket))).await;
    assert!(sent.stale, "{sent:?}");
    let error = sent.error.unwrap();
    assert!(error.starts_with("the copies of a reply on conversation #1017"), "{error}");
    assert!(error.ends_with("changed since it was approved; nothing was posted"), "{error}");
    assert!(posted(&host).is_empty());

    host.fake.hold(copied);
    let sent = ran(&host, started(case, TICKET_REPLY, "", Some(&ticket))).await;
    assert_eq!(sent.exit_code, Some(0), "{sent:?}");
    let said = "Posted the reply to ann@customer.example (cc carol@customer.example) on";
    assert!(sent.output.starts_with(said), "{}", sent.output);
    assert_eq!(posted(&host)[0]["cc"], json!(["carol@customer.example"]));
    assert_eq!(posted(&host)[0]["bcc"], json!([]));
}

#[tokio::test]
async fn a_reply_to_an_address_the_host_does_not_show_is_not_proposed_but_a_note_is() {
    let host = Host::new().await;
    let case = opened(&host).await;
    let mut odd = conversation();
    odd["customer"]["email"] = json!("\"ann@customer.example, and no one else\"@evil.example");
    host.hooked("convo.customer.reply.created", &odd).await;
    let refused = posting_of(&host, case, TicketOp::Reply, "Dear Ann,").await.unwrap_err();
    let wanted = "a reply on #1017 would go to an address the host does not show";
    assert!(refused.starts_with(wanted), "{refused}");
    assert!(!refused.contains("evil"), "{refused}");
    assert!(posting_of(&host, case, TicketOp::Note, "Odd address.").await.is_ok());
}

#[tokio::test]
async fn a_post_that_never_reaches_freescout_is_refused_and_says_where() {
    let unreachable: crate::connectors::FreeScout = serde_json::from_value(json!({
        "url": "http://127.0.0.1:1/help", "user": 7, "api_key": { "secret": "k" },
        "webhook_secret": { "secret": "h" }
    }))
    .unwrap();
    let posted = freescout::post(&unreachable, "k", 481, "note", "A note.", &[], &[]).await;
    let Posted::Refused(why) = posted else { panic!("{posted:?}") };
    let wanted = "connecting to FreeScout at http://127.0.0.1:1/help/api/conversations/481/threads";
    assert!(why.starts_with(wanted), "{why}");
}

async fn woken(host: &Host, case: i64) -> i64 {
    host.state
        .db
        .write(move |tx| {
            tx.execute(
                "UPDATE wakes SET status = 'running', started_at = queued_at WHERE case_id = ?1",
                [case],
            )?;
            Ok(tx.query_row("SELECT id FROM wakes WHERE case_id = ?1", [case], |r| r.get(0))?)
        })
        .await
        .unwrap()
}

async fn tool(host: &Host, case: i64, wake: i64, name: &'static str, args: Value) -> String {
    let (repo, now) = (host.state.repo(), host.state.now());
    let result = host
        .state
        .db
        .write(move |tx| {
            let caller = crate::tools::Caller { wake, case, bot: "sentinel" };
            crate::tools::run(tx, &repo, caller, name, &args, None, now)
        })
        .await
        .unwrap();
    serde_json::to_string(&result).unwrap()
}

async fn taken(host: &Host, case: i64, body: Value, proposal: Option<i64>) -> Started {
    host.state
        .db
        .write(move |tx| {
            crate::runs::queue(tx, case, "sentinel", None, proposal, &body, "freescout", false,
                               1)?;
            Ok(crate::runs::take(tx, None, 2)?.unwrap())
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn a_proposed_reply_shows_where_it_goes_and_its_run_posts_what_was_approved() {
    let host = Host::new().await;
    let case = opened(&host).await;
    let wake = woken(&host, case).await;
    let text = "Dear Ann,\n\nThe corrected invoice is attached.";
    let proposing = json!({
        "question": "Send Ann the corrected invoice?",
        "options": [{ "label": "Send" }, { "label": "Not yet" }],
        "proposal": { "option": "A", "action": "ticket.reply", "input": { "text": text } }
    });
    let said = tool(&host, case, wake, "propose", proposing).await;
    assert!(!said.contains("\"isError\":true"), "{said}");
    let told = "with p_1 on option A: ticket.reply to ann@customer.example on #1017. Choosing it \
                approves that reply's text and nothing else";
    assert!(said.contains(told), "{said}");
    let body = host.rows("SELECT body FROM proposals").await;
    let body: Value = serde_json::from_str(&body[0]).unwrap();
    let ticket = json!({ "connector": "freescout", "conversation": 481, "number": 1017,
                         "subject": "Invoice 2026-118 shows last month's hours",
                         "to": "ann@customer.example", "cc": [], "bcc": [], "kind": "reply",
                         "text": text });
    assert_eq!(body["ticket"], ticket);
    let hashed = host.rows("SELECT hash FROM proposals").await;
    assert_eq!(hashed[0], crate::proposals::hash(&body), "the approval covers the block");

    let started = taken(&host, case, body, Some(1)).await;
    assert_eq!(started.runner, "freescout");
    let run = started.id;
    let ran = ran(&host, started).await;
    assert_eq!(ran.exit_code, Some(0), "{ran:?}");
    let finished = ran.clone();
    host.state.db.write(move |tx| crate::runs::finish(tx, run, &finished, 3)).await.unwrap();
    let html = "<p>Dear Ann,</p><p>The corrected invoice is attached.</p>";
    assert_eq!(posted(&host)[0]["text"], json!(html));
    let line = host.rows("SELECT data FROM timeline WHERE kind = 'action'").await;
    let line: Value = serde_json::from_str(&line[0]).unwrap();
    assert_eq!((&line["conversation"], &line["to"]), (&json!("#1017"),
                                                      &json!("ann@customer.example")));
    let closed = tool(&host, case, wake, "case_update", json!({ "status": "resolved" })).await;
    let wanted = "Resolved: r_1 sent the reply, and the customer has not written since";
    assert!(closed.contains(wanted), "{closed}");
}

#[tokio::test]
async fn a_note_runs_by_itself_on_a_ticket_and_neither_runs_on_a_case_without_one() {
    let host = Host::new().await;
    let case = opened(&host).await;
    let wake = woken(&host, case).await;
    let act = json!({ "action": "ticket.note", "input": { "text": "Billing run checked." } });
    let said = tool(&host, case, wake, "act", act.clone()).await;
    assert!(said.contains("Queued as r_1: ticket.note"), "{said}");
    let body = host.rows("SELECT body FROM runs").await;
    let body: Value = serde_json::from_str(&body[0]).unwrap();
    assert_eq!((&body["ticket"]["conversation"], &body["ticket"]["kind"]),
               (&json!(481), &json!("note")));
    assert!(body["ticket"]["to"].is_null(), "a note goes to no one");

    let elsewhere = host
        .state
        .db
        .write(move |tx| {
            tx.execute(
                "INSERT INTO cases (bot, kind, title, status, priority, opened_at, updated_at)
                 VALUES ('sentinel', 'support', 'Other', 'open', 'normal', 1, 1)",
                [],
            )?;
            let case = tx.last_insert_rowid();
            tx.execute(
                "INSERT INTO wakes (case_id, bot, priority, status, queued_at, started_at)
                 VALUES (?1, 'sentinel', 'normal', 'running', 1, 1)",
                [case],
            )?;
            Ok((case, tx.last_insert_rowid()))
        })
        .await
        .unwrap();
    let refused = tool(&host, elsewhere.0, elsewhere.1, "act", act).await;
    assert!(refused.contains("ticket.note: this case has no FreeScout conversation"), "{refused}");
}

#[tokio::test]
async fn a_reply_whose_outcome_is_unknown_asks_the_owner_to_look_on_the_conversation() {
    let host = Host::new().await;
    let case = opened(&host).await;
    let ticket = approved(&host, case, "Dear Ann, it is fixed.").await;
    let body = json!({ "action": "ticket.reply", "input": { "text": "Dear Ann, it is fixed." },
                       "argv": [], "ticket": ticket });
    let question = host
        .state
        .db
        .write(move |tx| {
            let run = crate::runs::queue(tx, case, "sentinel", None, None, &body, "freescout",
                                         false, 1)?;
            crate::runs::take(tx, None, 2)?.unwrap();
            let lost = Ran {
                error: Some("help.example.com answers 502 Bad Gateway, after the request went out"
                    .into()),
                uncertain: true,
                ..Ran::default()
            };
            crate::runs::finish(tx, run, &lost, 3)?;
            let purpose = crate::cases::HostPurpose::UnknownOutcome { run: Some(run) };
            let ask = crate::cases::open_host_ask(tx, case, purpose)?.unwrap();
            let question = tx.query_row("SELECT question FROM asks WHERE id = ?1", [ask],
                                        |r| r.get(0))?;
            Ok((ask, question))
        })
        .await
        .unwrap();
    let wanted = "Whether FreeScout took r_1, the reply to ann@customer.example on conversation \
                  #1017, is unknown: help.example.com answers 502 Bad Gateway, after the request \
                  went out. Look for it on that conversation in FreeScout.";
    let (ask, question): (i64, String) = question;
    assert!(question.starts_with(wanted), "{question}");
    assert!(question.ends_with("Did it go out?"), "{question}");
    let evidence = host
        .state
        .db
        .write(move |tx| {
            let before = crate::sending::answered(tx, case)?;
            let it_did = crate::cases::Answer::Option("A".into());
            crate::cases::answer_ask(tx, ask, &it_did, "codescope", 4)?;
            Ok((before, crate::sending::answered(tx, case)?))
        })
        .await
        .unwrap();
    assert_eq!(evidence, (None, Some(1)), "the owner's it did makes it the sent reply");
}

#[tokio::test]
async fn a_note_whose_outcome_is_unknown_is_asked_about_as_a_note() {
    let host = Host::new().await;
    let case = opened(&host).await;
    let ticket = posting_of(&host, case, TicketOp::Note, "Billing run checked.").await.unwrap();
    let body = json!({ "action": "ticket.note", "input": { "text": "Billing run checked." },
                       "argv": [], "ticket": ticket });
    let question: String = host
        .state
        .db
        .write(move |tx| {
            let run = crate::runs::queue(tx, case, "sentinel", None, None, &body, "freescout",
                                         false, 1)?;
            crate::runs::take(tx, None, 2)?.unwrap();
            let lost = Ran { error: Some("the host stopped".into()), uncertain: true,
                             ..Ran::default() };
            crate::runs::finish(tx, run, &lost, 3)?;
            let purpose = crate::cases::HostPurpose::UnknownOutcome { run: Some(run) };
            let ask = crate::cases::open_host_ask(tx, case, purpose)?.unwrap();
            Ok(tx.query_row("SELECT question FROM asks WHERE id = ?1", [ask], |r| r.get(0))?)
        })
        .await
        .unwrap();
    let wanted = "Whether FreeScout took r_1, the note on conversation #1017, is unknown: the \
                  host stopped.";
    assert!(question.starts_with(wanted), "{question}");
    assert!(question.ends_with("Was it posted?") && !question.contains("reply"), "{question}");
}
