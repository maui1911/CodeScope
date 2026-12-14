use serde_json::{Value, json};

use super::*;

const NOW: Millis = 1_765_000_000_000;

/// A conversation as FreeScout's API and webhook send it, with the first mail and a reply from
/// its customer, newest first.
pub(crate) fn conversation() -> Value {
    let ann = json!({ "id": 12, "type": "customer", "firstName": "Ann", "lastName": "Smith",
                      "email": "ann@customer.example" });
    json!({
        "id": 481, "number": 1017, "threadsCount": 2, "type": "email", "folderId": 1,
        "status": "active", "state": "published",
        "subject": "Invoice 2026-118 shows last month's hours",
        "preview": "Thanks, but the hours are still wrong.", "mailboxId": 1, "assignee": null,
        "createdBy": ann, "createdAt": "2026-12-14T09:00:00Z",
        "updatedAt": "2026-12-14T09:30:00Z", "closedBy": null, "closedByUser": null,
        "closedAt": null, "customer": ann, "cc": [], "bcc": [], "customFields": [],
        "_embedded": { "threads": [
            { "id": 902, "type": "customer", "status": "active", "state": "published",
              "body": "<div>Thanks, but the hours are <b>still</b> wrong.</div>",
              "customer": ann, "createdBy": ann, "createdAt": "2026-12-14T09:30:00Z",
              "_embedded": { "attachments": [] } },
            { "id": 901, "type": "customer", "status": "active", "state": "published",
              "body": "<p>Hi,<br>invoice 2026-118 bills last month's hours.</p><p>Ann</p>",
              "customer": ann, "createdBy": ann, "createdAt": "2026-12-14T09:00:00Z",
              "_embedded": { "attachments": [] } }
        ] }
    })
}

/// `thread` added as the newest thread of `conversation`, by FreeScout user 7.
pub(crate) fn with_thread(mut conversation: Value, id: u64, kind: &str, body: &str) -> Value {
    let user = json!({ "id": 7, "type": "user", "firstName": "Bot", "lastName": "Host",
                       "email": "bots@example.com" });
    let thread = json!({ "id": id, "type": kind, "status": "active", "state": "published",
                         "body": body, "createdBy": user, "createdAt": "2026-12-14T10:00:00Z" });
    let threads = conversation["_embedded"]["threads"].as_array_mut().unwrap();
    threads.insert(0, thread);
    conversation["updatedAt"] = json!("2026-12-14T10:00:00Z");
    conversation
}

fn posted(event: &str, conversation: &Value) -> Result<Option<Draft>, String> {
    read("freescout", Some(event), conversation.to_string().as_bytes(), NOW)
}

fn event(event: &str, conversation: &Value) -> Event {
    posted(event, conversation).unwrap().unwrap().event
}

#[test]
fn a_signature_is_the_hmac_sha1_of_the_raw_body_in_base64() {
    let body = b"The quick brown fox jumps over the lazy dog";
    assert!(signs("key", body, "3nybhbi3iqa8ino29wqQcBydtNk="), "RFC 2202's vector");
    assert!(signs("key", body, " 3nybhbi3iqa8ino29wqQcBydtNk=\r\n"));
    assert!(!signs("key", b"The quick brown fox jumps over the lazy cat", "3nybhbi3iqa8ino29wqQcBydtNk="));
    assert!(!signs("other", body, "3nybhbi3iqa8ino29wqQcBydtNk="));
    assert!(!signs("key", body, "de7c9b85b8b78aa6bc8a7a36f70a90701c9db4d9"), "hex is not it");
    assert!(!signs("key", body, ""));
}

#[test]
fn a_new_conversation_is_a_ticket_from_its_customer_with_its_first_mail_as_text() {
    let created = event("convo.created", &conversation());
    assert_eq!(created.kind, CREATED);
    assert_eq!(created.id, "created/481");
    assert_eq!(created.connector, "freescout");
    assert_eq!(created.subject, "freescout:conversation/481");
    assert_eq!(created.title, "Invoice 2026-118 shows last month's hours");
    assert_eq!(created.actor, Some(json!({ "freescout": "customer/12" })));
    assert_eq!(created.occurred_at, "2026-12-14T09:00:00Z");
    assert!(created.body.contains("FreeScout conversation #1017"), "{}", created.body);
    assert!(created.body.contains("Ann Smith <ann@customer.example>"), "{}", created.body);
    assert!(created.body.contains("invoice 2026-118 bills last month's hours"), "{}", created.body);
    assert!(!created.body.contains("<p>") && !created.body.contains("still"), "{}", created.body);
    assert_eq!(created.data["conversation"]["number"], json!(1017));
    assert_eq!(created.data["conversation"]["status"], json!("active"));
    assert_eq!(created.data["customer"]["email"], json!("ann@customer.example"));
    assert_eq!(created.data["thread"]["id"], json!(901));
    assert_eq!(created.data["event"], json!("convo.created"));
}

#[test]
fn a_reply_is_the_newest_thread_of_its_kind_whatever_the_order_sent() {
    let mut oldest_first = conversation();
    oldest_first["_embedded"]["threads"].as_array_mut().unwrap().reverse();
    for sent in [conversation(), oldest_first] {
        let reply = event("convo.customer.reply.created", &sent);
        assert_eq!((reply.kind.as_str(), reply.id.as_str()), (CUSTOMER_REPLY, "thread/902"));
        assert!(reply.body.contains("Thanks, but the hours are still wrong."), "{}", reply.body);
        assert!(!reply.body.contains("bills last month"), "{}", reply.body);
        assert_eq!(reply.actor, Some(json!({ "freescout": "customer/12" })));
        assert_eq!(reply.occurred_at, "2026-12-14T09:30:00Z");
    }
}

#[test]
fn what_happened_in_freescout_itself_comes_from_no_one_outside() {
    let noted = with_thread(conversation(), 903, "note", "<p>Checked the invoice run.</p>");
    let note = event("convo.note.created", &noted);
    assert_eq!((note.kind.as_str(), note.id.as_str()), (NOTE_ADDED, "thread/903"));
    assert_eq!(note.actor, None);
    assert!(note.body.contains("Checked the invoice run."), "{}", note.body);
    assert!(note.body.contains("Bot Host (FreeScout user 7)"), "{}", note.body);
    assert_eq!(note.title, "Note on #1017: Invoice 2026-118 shows last month's hours");

    let answered = with_thread(conversation(), 904, "message", "Fixed, see the new invoice.");
    let reply = event("convo.agent.reply.created", &answered);
    assert_eq!((reply.kind.as_str(), reply.id.as_str(), reply.actor), (AGENT_REPLY, "thread/904", None));

    let mut closed = conversation();
    closed["status"] = json!("closed");
    let status = event("convo.status", &closed);
    assert_eq!(status.kind, STATUS_CHANGED);
    assert_eq!(status.id, "status/481/closed/2026-12-14T09:30:00Z");
    assert_eq!(status.title, "#1017 is closed: Invoice 2026-118 shows last month's hours");
    assert_eq!(status.actor, None);
    assert_eq!(status.data["thread"], Value::Null);

    let mut by_agent = conversation();
    by_agent["createdBy"] = json!({ "id": 3, "type": "user", "email": "me@example.com" });
    assert_eq!(event("convo.created", &by_agent).actor, None, "the owner's staff opened it");
    let mut by_nobody = conversation();
    by_nobody["createdBy"] = Value::Null;
    by_nobody["_embedded"]["threads"][1]["createdBy"] = Value::Null;
    let unknown = event("convo.created", &by_nobody);
    assert_eq!(unknown.actor, Some(json!({ "freescout": "unknown" })), "no author is outside");
}

#[test]
fn an_event_the_host_does_not_follow_is_ignored_and_a_broken_one_refused() {
    assert_eq!(posted("convo.assigned", &conversation()), Ok(None));
    assert_eq!(posted("customer.created", &json!({ "id": 12 })), Ok(None));
    let none = read("freescout", None, b"{}", NOW).unwrap_err();
    assert!(none.contains("X-FreeScout-Event"), "{none}");
    let junk = read("freescout", Some("convo.created"), b"not json", NOW).unwrap_err();
    assert!(junk.contains("no conversation"), "{junk}");
    for id in [json!(0), json!("481"), json!(-1), Value::Null] {
        let mut odd = conversation();
        odd["id"] = id.clone();
        assert!(posted("convo.created", &odd).is_err(), "{id}");
    }
    let note = posted("convo.note.created", &conversation()).unwrap_err();
    assert!(note.contains("holds no note thread"), "{note}");
}

#[test]
fn what_a_customer_wrote_reaches_a_title_as_one_short_line_and_the_text_clipped() {
    let mut odd = conversation();
    odd["subject"] = json!(format!("Invoice\r\nBcc: x@evil.example {}", "x".repeat(400)));
    odd["_embedded"]["threads"][1]["body"] = json!(format!("<p>{}</p>", "word ".repeat(9_000)));
    let created = event("convo.created", &odd);
    assert!(!created.title.contains(['\r', '\n']), "{}", created.title);
    assert!(created.title.starts_with("Invoice Bcc: x@evil.example"), "{}", created.title);
    assert!(created.title.chars().count() <= TITLE_MAX + 1, "{}", created.title.len());
    assert!(created.body.chars().count() <= TEXT_MAX + 1, "{}", created.body.len());
    let mut no_subject = conversation();
    no_subject["subject"] = Value::Null;
    assert_eq!(event("convo.created", &no_subject).title, "FreeScout conversation #1017");
}
