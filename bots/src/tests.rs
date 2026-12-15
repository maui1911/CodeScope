use std::fs;

use codescope_bots_proto::{AskOption, CaseKind, CaseStatus, Event, Priority};
use serde_json::{Value, json};

use crate::cases::{self, Answer, Asker, NewAsk};
use crate::config::{Repo, tests::write_repo};
use crate::router::{self, Delivery, How, Routed, codescope_subject};
use crate::store::{Store, log_after};
use crate::time::{DAY, HOUR, MINUTE, Millis};
use crate::wakes::{self, Outcome, Started};

struct Host {
    store: Store,
    repo: Repo,
    _dir: tempfile::TempDir,
}

const CONCIERGE_WATCHES: &str = r#"[
  { "id": "ticket", "on": { "connector": "freescout" }, "kind": "support",
    "priority": "normal", "prompt": "Draft an answer." },
  { "id": "outage", "on": { "connector": "kuma", "kind": "monitor.down" },
    "priority": "normal", "prompt": "Tell customers if needed." }
]"#;

impl Host {
    fn new() -> Self {
        Self::with(|_| {})
    }

    fn with(change: impl FnOnce(&std::path::Path)) -> Self {
        let dir = tempfile::tempdir().unwrap();
        write_repo(dir.path());
        change(dir.path());
        let repo = Repo::load(dir.path()).unwrap();
        Host {
            store: Store::in_memory().unwrap(),
            repo,
            _dir: dir,
        }
    }

    fn with_concierge() -> Self {
        Self::with(|root| {
            let bot = root.join("bots/concierge");
            fs::create_dir_all(&bot).unwrap();
            fs::write(
                bot.join("bot.json"),
                r#"{ "name": "Concierge", "purpose": "Support.",
                     "backend": { "agent": "claude" } }"#,
            )
            .unwrap();
            fs::write(bot.join("watches.json"), CONCIERGE_WATCHES).unwrap();
        })
    }

    fn route(&mut self, event: &Event, identity: Option<&str>, now: Millis) -> Routed {
        let tx = self.store.begin().unwrap();
        let routed = router::route(&tx, &self.repo, event, identity, now).unwrap();
        tx.commit().unwrap();
        routed
    }

    fn start_next(&mut self, now: Millis) -> Option<Started> {
        self.start_next_if(&|_| true, now)
    }

    fn start_next_if(&mut self, allows: &dyn Fn(Priority) -> bool, now: Millis) -> Option<Started> {
        let tx = self.store.begin().unwrap();
        let started = wakes::start_next(&tx, &self.repo, allows, now).unwrap();
        tx.commit().unwrap();
        started
    }

    fn finish(&mut self, wake: i64, outcome: Outcome, now: Millis) {
        let tx = self.store.begin().unwrap();
        wakes::finish(&tx, wake, &outcome, now).unwrap();
        tx.commit().unwrap();
    }

    fn case(&self, id: i64) -> cases::Case {
        cases::get(self.store.conn(), id).unwrap().unwrap()
    }

    fn wake_status(&self, wake: i64) -> String {
        self.store
            .conn()
            .query_row("SELECT status FROM wakes WHERE id = ?1", [wake], |r| {
                r.get(0)
            })
            .unwrap()
    }

    fn log_kinds(&self) -> Vec<String> {
        log_after(self.store.conn(), 0, 10_000)
            .unwrap()
            .into_iter()
            .map(|e| e.kind)
            .collect()
    }
}

fn kuma(id: &str, kind: &str, monitor: u32) -> Event {
    Event {
        id: id.into(),
        connector: "kuma".into(),
        kind: kind.into(),
        subject: format!("kuma:monitor/{monitor}"),
        actor: None,
        to: None,
        occurred_at: "2026-12-10T03:12:41Z".into(),
        title: format!("monitor {monitor} {kind}"),
        body: String::new(),
        data: Value::Null,
    }
}

fn ticket(id: &str, conversation: u32, from: &str) -> Event {
    Event {
        id: id.into(),
        connector: "freescout".into(),
        kind: "ticket.created".into(),
        subject: format!("freescout:conversation/{conversation}"),
        actor: Some(json!({ "email": from })),
        to: None,
        occurred_at: String::new(),
        title: String::new(),
        body: "\n  My invoice is wrong.\nPlease fix.".into(),
        data: Value::Null,
    }
}

fn owner_message(id: &str, to: Option<&str>, subject: &str, text: &str) -> Event {
    Event {
        id: id.into(),
        connector: "codescope".into(),
        kind: "message".into(),
        subject: subject.into(),
        actor: Some(json!({ "codescope": "d_1" })),
        to: to.map(Into::into),
        occurred_at: String::new(),
        title: String::new(),
        body: text.into(),
        data: Value::Null,
    }
}

fn delivered(routed: &Routed) -> &[Delivery] {
    match routed {
        Routed::Delivered { deliveries, .. } => deliveries,
        other => panic!("not delivered: {other:?}"),
    }
}

fn single(routed: &Routed) -> &Delivery {
    let deliveries = delivered(routed);
    assert_eq!(deliveries.len(), 1, "{deliveries:?}");
    &deliveries[0]
}

fn option(key: &str) -> AskOption {
    AskOption {
        key: key.into(),
        label: key.into(),
        detail: String::new(),
        recommended: false,
    }
}

fn open_bot_ask(host: &mut Host, case: i64, now: Millis) -> i64 {
    let tx = host.store.begin().unwrap();
    let ask = cases::open_ask(
        &tx,
        &NewAsk {
            case,
            asker: Asker::Bot("sentinel"),
            question: "Restart the api container?",
            options: vec![option("A"), option("B")],
            expires_at: None,
            on_expiry: None,
        },
        now,
    )
    .unwrap();
    tx.commit().unwrap();
    ask
}

#[test]
fn a_monitor_going_down_opens_an_urgent_case_and_queues_a_wake() {
    let mut host = Host::new();
    let routed = host.route(&kuma("e1", "monitor.down", 12), None, 1_000);
    let delivery = single(&routed);
    assert_eq!(delivery.bot, "sentinel");
    assert_eq!(delivery.how, How::Opened);
    let case = host.case(delivery.case.unwrap());
    assert_eq!(case.kind, CaseKind::Incident);
    assert_eq!(case.priority, Priority::Urgent);
    assert!(!case.tainted, "a machine taints nothing");
    assert_eq!(case.title, "monitor 12 monitor.down");
    let started = host.start_next(1_001).unwrap();
    assert_eq!(started.case, case.id);
    assert_eq!(started.priority, Priority::Urgent);
    assert_eq!(started.events.len(), 1);
    assert!(host.log_kinds().contains(&"case.opened".to_string()));
    let watch: Option<String> = host
        .store
        .conn()
        .query_row(
            "SELECT watch FROM case_events WHERE event_id = ?1",
            [started.events[0]],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(watch.as_deref(), Some("monitor-down"));
}

#[test]
fn a_second_delivery_of_the_same_event_changes_nothing() {
    let mut host = Host::new();
    host.route(&kuma("e1", "monitor.down", 12), None, 1_000);
    let before = host.log_kinds().len();
    assert_eq!(
        host.route(&kuma("e1", "monitor.down", 12), None, 2_000),
        Routed::Duplicate
    );
    assert_eq!(host.log_kinds().len(), before);
}

#[test]
fn a_flapping_monitor_wakes_its_bot_once() {
    let mut host = Host::new();
    let first = host.route(&kuma("e1", "monitor.down", 12), None, 1_000);
    let wake = single(&first).wake.unwrap();
    for n in 2..=40 {
        let again = host.route(&kuma(&format!("e{n}"), "monitor.down", 12), None, 1_000 + n);
        let delivery = single(&again);
        assert_eq!(delivery.how, How::Joined);
        assert_eq!(delivery.wake, Some(wake), "folded into the queued wake");
    }
    let started = host.start_next(2_000).unwrap();
    assert_eq!(started.wake, wake);
    assert_eq!(started.events.len(), 40);
    assert!(host.start_next(2_001).is_none());
}

#[test]
fn events_during_a_wake_wait_for_the_next_one() {
    let mut host = Host::new();
    host.route(&kuma("e1", "monitor.down", 12), None, 1_000);
    let first = host.start_next(1_001).unwrap();
    let during = host.route(&kuma("e2", "monitor.down", 12), None, 1_002);
    let next = single(&during).wake.unwrap();
    assert_ne!(next, first.wake);
    assert!(
        host.start_next(1_003).is_none(),
        "one wake per case at a time"
    );
    host.finish(first.wake, Outcome::Done, 1_004);
    let second = host.start_next(1_005).unwrap();
    assert_eq!(second.wake, next);
    assert_eq!(second.events.len(), 1);
}

#[test]
fn an_attach_watch_joins_an_open_case_and_drops_the_rest() {
    let mut host = Host::new();
    let down = host.route(&kuma("e1", "monitor.down", 12), None, 1_000);
    let case = single(&down).case.unwrap();
    let up = host.route(&kuma("e2", "monitor.up", 12), None, 2_000);
    assert_eq!(single(&up).how, How::Joined);
    assert_eq!(single(&up).case, Some(case));
    let tx = host.store.begin().unwrap();
    cases::resolve(&tx, case, "owner", 3_000).unwrap();
    tx.commit().unwrap();
    let late = host.route(&kuma("e3", "monitor.up", 12), None, 4_000);
    assert_eq!(single(&late).how, How::Dropped, "attach never reopens");
    let other = host.route(&kuma("e4", "monitor.up", 13), None, 4_000);
    assert_eq!(single(&other).how, How::Dropped);
    assert!(host.log_kinds().contains(&"event.dropped".to_string()));
}

const QUIET_WATCHES: &str = r#"[
  { "id": "ticket", "on": { "connector": "freescout", "kind": "ticket.created" },
    "kind": "support", "priority": "normal", "prompt": "Draft an answer." },
  { "id": "staff", "on": { "connector": "freescout" }, "case": "attach", "wake": false,
    "prompt": "A colleague's word on the ticket." }
]"#;

fn with_quiet_watch() -> Host {
    Host::with(|root| {
        let bot = root.join("bots/concierge");
        fs::create_dir_all(&bot).unwrap();
        let config = r#"{ "name": "Concierge", "purpose": "Support.",
                          "backend": { "agent": "claude" } }"#;
        fs::write(bot.join("bot.json"), config).unwrap();
        fs::write(bot.join("watches.json"), QUIET_WATCHES).unwrap();
    })
}

fn ticket_kind(id: &str, kind: &str, from: &str) -> Event {
    Event { kind: kind.into(), ..ticket(id, 7, from) }
}

#[test]
fn a_quiet_watch_joins_the_open_case_without_a_wake_and_the_next_wake_reads_it() {
    let mut host = with_quiet_watch();
    let opened = host.route(&ticket("t1", 7, "ann@example.com"), Some("email"), 1_000);
    let case = single(&opened).case.unwrap();
    let first = host.start_next(1_001).unwrap();
    // A note that comes in while the bot works does not wake it once it is done.
    let during = host.route(&ticket_kind("t2", "ticket.note_added", "bob@example.com"),
                            Some("email"), 1_002);
    assert_eq!(single(&during).how, How::Joined);
    assert_eq!(single(&during).case, Some(case));
    assert_eq!(single(&during).wake, None, "a quiet watch wakes no one");
    host.finish(first.wake, Outcome::Done, 1_003);
    let after = host.route(&ticket_kind("t3", "ticket.status_changed", "bob@example.com"),
                           Some("email"), 1_004);
    assert_eq!(single(&after).wake, None);
    assert!(host.start_next(1_005).is_none(), "nothing queued for the quiet events");
    // The owner writes on the case: that wake carries the quiet events with it.
    let subject = codescope_subject(case);
    host.route(&owner_message("m1", None, &subject, "Any news?"), Some("codescope"), 1_006);
    let next = host.start_next(1_007).unwrap();
    assert_eq!(next.case, case);
    assert_eq!(next.events.len(), 3, "both quiet events and the owner's");
}

#[test]
fn a_quiet_watch_without_an_open_case_drops_its_event() {
    let mut host = with_quiet_watch();
    let note = host.route(&ticket_kind("t1", "ticket.note_added", "bob@example.com"),
                          Some("email"), 1_000);
    assert_eq!(single(&note).how, How::Dropped);
}

#[test]
fn an_answered_ask_wakes_for_the_events_it_held_but_not_for_quiet_ones() {
    let mut host = with_quiet_watch();
    let opened = host.route(&ticket("t1", 7, "ann@example.com"), Some("email"), 1_000);
    let case = single(&opened).case.unwrap();
    let first = host.start_next(1_001).unwrap();
    host.finish(first.wake, Outcome::Done, 1_002);
    let tx = host.store.begin().unwrap();
    let asked = NewAsk {
        case,
        asker: Asker::Bot("concierge"),
        question: "Send the reply?",
        options: vec![option("A"), option("B")],
        expires_at: None,
        on_expiry: None,
    };
    let ask = cases::open_ask(&tx, &asked, 1_003).unwrap();
    tx.commit().unwrap();
    host.route(&ticket_kind("t2", "ticket.note_added", "bob@example.com"), Some("email"), 1_004);
    let tx = host.store.begin().unwrap();
    cases::answer_ask(&tx, ask, &Answer::Option("A".into()), "codescope:d_1", 1_005).unwrap();
    tx.commit().unwrap();
    let answered = host.start_next(1_006).unwrap();
    let carried = answered.events.len();
    host.finish(answered.wake, Outcome::Done, 1_007);
    assert!(host.start_next(1_008).is_none(), "the quiet note queues nothing: {carried}");
}

#[test]
fn an_urgent_quiet_event_lets_no_wake_past_an_open_ask() {
    let mut host = Host::with(|root| {
        let bot = root.join("bots/concierge");
        fs::create_dir_all(&bot).unwrap();
        let config = r#"{ "name": "Concierge", "purpose": "Support.",
                          "backend": { "agent": "claude" } }"#;
        fs::write(bot.join("bot.json"), config).unwrap();
        let quiet = r#""wake": false,"#;
        let urgent = QUIET_WATCHES.replace(quiet, r#""wake": false, "priority": "urgent","#);
        fs::write(bot.join("watches.json"), urgent).unwrap();
    });
    let opened = host.route(&ticket("t1", 7, "ann@example.com"), Some("email"), 1_000);
    let case = single(&opened).case.unwrap();
    let first = host.start_next(1_001).unwrap();
    let again = host.route(&ticket("t2", 7, "ann@example.com"), Some("email"), 1_002);
    assert!(single(&again).wake.is_some(), "a second wake waits for the first");
    let tx = host.store.begin().unwrap();
    let asked = NewAsk {
        case,
        asker: Asker::Bot("concierge"),
        question: "Send the reply?",
        options: vec![option("A"), option("B")],
        expires_at: None,
        on_expiry: None,
    };
    cases::open_ask(&tx, &asked, 1_003).unwrap();
    tx.commit().unwrap();
    host.finish(first.wake, Outcome::Done, 1_004);
    assert!(host.start_next(1_005).is_none(), "the open ask holds the waiting wake");
    host.route(&ticket_kind("t3", "ticket.note_added", "bob@example.com"), Some("email"), 1_006);
    assert!(host.start_next(1_007).is_none(), "a quiet event passes no ask, urgent or not");
}

#[test]
fn a_quiet_watch_needs_case_attach() {
    let mut watches: Value = serde_json::from_str(QUIET_WATCHES).unwrap();
    watches[1]["case"] = json!("open");
    let dir = tempfile::tempdir().unwrap();
    write_repo(dir.path());
    let bot = dir.path().join("bots/concierge");
    fs::create_dir_all(&bot).unwrap();
    let config = r#"{ "name": "Concierge", "purpose": "Support.",
                      "backend": { "agent": "claude" } }"#;
    fs::write(bot.join("bot.json"), config).unwrap();
    fs::write(bot.join("watches.json"), watches.to_string()).unwrap();
    let refused = Repo::load(dir.path()).unwrap_err().to_string();
    assert!(refused.contains("\"wake\": false"), "{refused}");
}

#[test]
fn a_recently_resolved_case_reopens_and_an_old_one_is_followed() {
    let mut host = Host::new();
    let first = host.route(&kuma("e1", "monitor.down", 12), None, 1_000);
    let case = single(&first).case.unwrap();
    let tx = host.store.begin().unwrap();
    cases::resolve(&tx, case, "owner", 2_000).unwrap();
    tx.commit().unwrap();
    let soon = host.route(&kuma("e2", "monitor.down", 12), None, 2_000 + HOUR);
    assert_eq!(single(&soon).how, How::Reopened);
    assert_eq!(single(&soon).case, Some(case));
    assert_eq!(host.case(case).status, CaseStatus::Open);
    let tx = host.store.begin().unwrap();
    cases::resolve(&tx, case, "owner", 3 * HOUR).unwrap();
    tx.commit().unwrap();
    let later = host.route(&kuma("e3", "monitor.down", 12), None, 3 * HOUR + DAY);
    assert_eq!(single(&later).how, How::Opened);
    let new_case = host.case(single(&later).case.unwrap());
    assert_ne!(new_case.id, case);
    assert_eq!(new_case.follows, Some(case));
}

#[test]
fn one_event_can_wake_several_bots_on_cases_of_their_own() {
    let mut host = Host::with_concierge();
    let routed = host.route(&kuma("e1", "monitor.down", 12), None, 1_000);
    let deliveries = delivered(&routed);
    let bots: Vec<&str> = deliveries.iter().map(|d| d.bot.as_str()).collect();
    assert_eq!(bots, ["concierge", "sentinel"]);
    assert_ne!(deliveries[0].case, deliveries[1].case);
    assert_eq!(
        host.case(deliveries[0].case.unwrap()).priority,
        Priority::Normal
    );
}

#[test]
fn outside_text_taints_a_case_for_good() {
    let mut host = Host::with_concierge();
    let routed = host.route(
        &ticket("t1", 481, "customer@example.org"),
        Some("email"),
        1_000,
    );
    let delivery = single(&routed);
    let case = host.case(delivery.case.unwrap());
    assert!(case.tainted);
    assert_eq!(case.kind, CaseKind::Support);
    assert_eq!(case.title, "My invoice is wrong.");
}

#[test]
fn the_owners_unauthenticated_mail_is_outside_text() {
    let mut host = Host::with_concierge();
    let routed = host.route(&ticket("t1", 481, "me@example.com"), Some("email"), 1_000);
    assert!(host.case(single(&routed).case.unwrap()).tainted);
}

#[test]
fn a_message_from_the_owner_to_a_bot_opens_a_chat_and_never_waits() {
    let mut host = Host::new();
    let routed = host.route(
        &owner_message("m1", Some("sentinel"), "codescope:chat/1", "How is web-2?"),
        Some("codescope"),
        1_000,
    );
    let delivery = single(&routed);
    let case = host.case(delivery.case.unwrap());
    assert_eq!(case.kind, CaseKind::Chat);
    assert_eq!(case.priority, Priority::Normal, "a question is no alarm");
    let first = host.start_next(1_000).unwrap();
    assert_eq!(first.priority, Priority::Urgent, "and is answered first");
    assert_eq!(case.title, "How is web-2?");
    assert!(!case.tainted);
    let on_case = host.route(
        &owner_message(
            "m2",
            Some("sentinel"),
            &codescope_subject(case.id),
            "And web-3?",
        ),
        Some("codescope"),
        1_001,
    );
    assert_eq!(single(&on_case).how, How::Joined);
    assert_eq!(single(&on_case).case, Some(case.id));
}

#[test]
fn a_message_from_the_owner_leaves_the_priority_of_the_case_it_joins() {
    let mut host = Host::with_concierge();
    let opened = host.route(&ticket("t0", 7, "a@example.com"), None, 1_000);
    let case = single(&opened).case.unwrap();
    assert_eq!(host.case(case).priority, Priority::Normal);
    let say = owner_message("m1", Some("concierge"), &codescope_subject(case), "Any news?");
    for kept in [Priority::Normal, Priority::Background] {
        let set = "UPDATE cases SET priority = ?1 WHERE id = ?2";
        host.store.conn().execute(set, rusqlite::params![kept.as_str(), case]).unwrap();
        let say = Event { id: format!("m-{}", kept.as_str()), ..say.clone() };
        host.route(&say, Some("codescope"), 1_001);
        assert_eq!(host.case(case).priority, kept);
    }
    assert_eq!(host.start_next(1_002).unwrap().priority, Priority::Urgent);
}

#[test]
fn a_wake_is_told_the_last_messages_earlier_wakes_on_its_case_had() {
    let mut host = Host::with_concierge();
    let told = |host: &Host, wake: &Started| {
        crate::instructions::facts(host.store.conn(), wake.wake, wake.case, &wake.events).unwrap()
    };
    let opened = host.route(&ticket("t0", 7, "a@example.com"), None, 1_000);
    let case = single(&opened).case.unwrap();
    let first = host.start_next(1_001).unwrap();
    assert!(told(&host, &first).before.is_empty());
    host.finish(first.wake, Outcome::Done, 1_002);

    let subject = codescope_subject(case);
    let say = owner_message("m1", Some("concierge"), &subject, &"é".repeat(4_000));
    host.route(&say, Some("codescope"), 2_000);
    let second = host.start_next(2_001).unwrap();
    let facts = told(&host, &second);
    let had: Vec<_> = facts.before.iter().map(|b| (b.wake, b.event.origin.as_str())).collect();
    assert_eq!(had, [(first.wake, "outsider")], "its own event is no earlier one");
    host.finish(second.wake, Outcome::Done, 2_002);

    // Mail after mail: the owner's one message stays.
    for at in 1..=6 {
        host.route(&ticket(&format!("t{at}"), 7, "a@example.com"), None, 3_000 * at);
        let wake = host.start_next(3_000 * at + 1).unwrap();
        host.finish(wake.wake, Outcome::Done, 3_000 * at + 2);
    }
    let asks = owner_message("m2", Some("concierge"), &subject, "And now?");
    host.route(&asks, Some("codescope"), 30_000);
    let last = host.start_next(30_001).unwrap();
    assert_eq!(last.case, case);
    let facts = told(&host, &last);
    let from: Vec<&str> = facts.before.iter().map(|b| b.event.origin.as_str()).collect();
    assert_eq!(from, ["owner", "outsider", "outsider", "outsider", "outsider"]);
    assert_eq!(facts.before[0].wake, second.wake);
    let body = &facts.before[0].event.body;
    assert!(body.ends_with("\n(cut at 4096 bytes)"), "{}", body.len());
}

#[test]
fn a_message_whose_wake_did_not_finish_is_not_called_answered() {
    let mut host = Host::new();
    let say = |host: &mut Host, id: &str, subject: &str, now| {
        let message = owner_message(id, Some("sentinel"), subject, id);
        single(&host.route(&message, Some("codescope"), now)).case.unwrap()
    };
    let case = say(&mut host, "m1", "codescope:chat/1", 1_000);
    let subject = codescope_subject(case);
    let done = host.start_next(1_001).unwrap();
    host.finish(done.wake, Outcome::Done, 1_002);
    say(&mut host, "m2", &subject, 2_000);
    let overran = host.start_next(2_001).unwrap();
    host.finish(overran.wake, Outcome::Overran, 2_002);
    say(&mut host, "m3", &subject, 3_000);
    for at in [3_001, 3_003] {
        let failed = host.start_next(at).unwrap();
        host.finish(failed.wake, Outcome::Failed("no agent".into()), at + 1);
    }
    say(&mut host, "m4", &subject, 4_000);
    let last = host.start_next(4_001).unwrap();
    let before = |host: &Host, wake: &Started| -> Vec<(String, bool)> {
        crate::instructions::facts(host.store.conn(), wake.wake, case, &wake.events)
            .unwrap()
            .before
            .into_iter()
            .map(|before| (before.event.body, before.finished))
            .collect()
    };
    let said = |id: &str, finished| (id.to_string(), finished);
    assert_eq!(before(&host, &last), [said("m1", true), said("m2", false), said("m3", false)]);
    host.finish(last.wake, Outcome::Done, 4_002);

    // The failed wake, woken again by the owner, hears what came after it too.
    let tx = host.store.begin().unwrap();
    wakes::retry_failed(&tx, overran.wake + 1, 5_000).unwrap();
    tx.commit().unwrap();
    let again = host.start_next(5_001).unwrap();
    assert_eq!(again.wake, overran.wake + 1);
    assert_eq!(before(&host, &again), [said("m1", true), said("m2", false), said("m4", true)]);
}

#[test]
fn nobody_but_the_owner_can_address_a_bot() {
    let mut host = Host::with_concierge();
    let mut forged = ticket("t1", 481, "customer@example.org");
    forged.to = Some("sentinel".into());
    let routed = host.route(&forged, Some("email"), 1_000);
    assert_eq!(
        single(&routed).bot,
        "concierge",
        "the watch decides, not the sender"
    );
}

#[test]
fn an_owner_message_no_watch_takes_goes_to_the_default_bot() {
    let mut host = Host::new();
    let mut message = owner_message("m1", None, "codescope:chat/1", "status?");
    message.connector = "codescope".into();
    let routed = host.route(&message, Some("codescope"), 1_000);
    assert_eq!(single(&routed).bot, "sentinel");
}

#[test]
fn an_event_no_bot_takes_lands_on_the_host_case() {
    let mut host = Host::new();
    let routed = host.route(&kuma("e1", "kuma.message", 0), None, 1_000);
    let Routed::Unmatched { case, .. } = routed else {
        panic!("{routed:?}")
    };
    assert_eq!(host.case(case).kind, CaseKind::Host);
    assert!(
        host.start_next(1_001).is_none(),
        "the host case wakes no bot"
    );
}

#[test]
fn a_connector_cannot_put_events_on_another_connectors_subjects() {
    let mut host = Host::new();
    let mut event = kuma("e1", "monitor.down", 12);
    event.subject = "freescout:conversation/481".into();
    let tx = host.store.begin().unwrap();
    assert!(router::route(&tx, &host.repo, &event, None, 1_000).is_err());
    event.subject = "kuma:".into();
    assert!(router::route(&tx, &host.repo, &event, None, 1_000).is_err());
    event.connector = "host".into();
    event.subject = "host:case".into();
    assert!(router::route(&tx, &host.repo, &event, None, 1_000).is_err());
}

#[test]
fn an_open_ask_holds_ordinary_events_until_it_is_answered() {
    let mut host = Host::with_concierge();
    let routed = host.route(
        &ticket("t1", 481, "customer@example.org"),
        Some("email"),
        1_000,
    );
    let case = single(&routed).case.unwrap();
    let wake = host.start_next(1_001).unwrap();
    let tx = host.store.begin().unwrap();
    let ask = cases::open_ask(
        &tx,
        &NewAsk {
            case,
            asker: Asker::Bot("concierge"),
            question: "Send this reply?",
            options: vec![option("A"), option("B")],
            expires_at: None,
            on_expiry: None,
        },
        1_002,
    )
    .unwrap();
    tx.commit().unwrap();
    host.finish(wake.wake, Outcome::Done, 1_003);
    let mut reply = ticket("t2", 481, "customer@example.org");
    reply.kind = "ticket.customer_reply".into();
    let held = host.route(&reply, Some("email"), 1_004);
    assert_eq!(single(&held).wake, None, "held by the open ask");
    assert!(host.start_next(1_005).is_none());
    let tx = host.store.begin().unwrap();
    cases::answer_ask(&tx, ask, &Answer::Option("A".into()), "codescope", 1_006).unwrap();
    tx.commit().unwrap();
    let next = host.start_next(1_007).unwrap();
    assert_eq!(next.bot, "concierge");
    assert_eq!(
        next.priority,
        Priority::Urgent,
        "the owner's answer never waits"
    );
    assert_eq!(next.events.len(), 2, "the held reply and the answer");
}

#[test]
fn urgent_events_and_the_owner_pass_an_open_ask() {
    let mut host = Host::new();
    let routed = host.route(&kuma("e1", "monitor.down", 12), None, 1_000);
    let case = single(&routed).case.unwrap();
    let wake = host.start_next(1_001).unwrap();
    open_bot_ask(&mut host, case, 1_002);
    host.finish(wake.wake, Outcome::Done, 1_003);
    let urgent = host.route(&kuma("e2", "monitor.down", 12), None, 1_004);
    assert!(single(&urgent).wake.is_some());
    let owner = host.route(
        &owner_message("m1", Some("sentinel"), &codescope_subject(case), "Go ahead"),
        Some("codescope"),
        1_005,
    );
    assert_eq!(single(&owner).wake, single(&urgent).wake);
}

#[test]
fn an_expired_ask_wakes_its_bot_with_the_fallback() {
    let mut host = Host::new();
    let routed = host.route(&kuma("e1", "monitor.down", 12), None, 1_000);
    let case = single(&routed).case.unwrap();
    let wake = host.start_next(1_001).unwrap();
    let tx = host.store.begin().unwrap();
    cases::open_ask(
        &tx,
        &NewAsk {
            case,
            asker: Asker::Bot("sentinel"),
            question: "Restart?",
            options: vec![option("A"), option("B")],
            expires_at: Some(1_000 + HOUR),
            on_expiry: Some("B"),
        },
        1_002,
    )
    .unwrap();
    wakes::finish(&tx, wake.wake, &Outcome::Done, 1_003).unwrap();
    cases::expire_asks(&tx, 1_000 + HOUR).unwrap();
    tx.commit().unwrap();
    let next = host.start_next(1_000 + HOUR + 1).unwrap();
    assert_eq!(next.priority, Priority::Urgent, "the case's priority");
    assert_eq!(host.case(case).status, CaseStatus::Open);
}

/// The host asks by itself to send a saved draft: the bot never saw that question, and an answer
/// of only "B" had it ask its owner what B stood for.
#[test]
fn an_answer_tells_the_bot_the_question_and_what_the_option_said() {
    let mut host = Host::new();
    let routed = host.route(&kuma("e1", "monitor.down", 12), None, 1_000);
    let case = single(&routed).case.unwrap();
    let wake = host.start_next(1_001).unwrap();
    let tx = host.store.begin().unwrap();
    let no = AskOption { label: "Don't send it".into(), ..option("B") };
    let ask = cases::open_ask(
        &tx,
        &NewAsk {
            case,
            asker: Asker::Bot("sentinel"),
            question: "Send draft 2?",
            options: vec![option("A"), no],
            expires_at: None,
            on_expiry: None,
        },
        1_002,
    )
    .unwrap();
    wakes::finish(&tx, wake.wake, &Outcome::Done, 1_003).unwrap();
    cases::answer_ask(&tx, ask, &Answer::Option("B".into()), "codescope:d_1", 1_004).unwrap();
    let sql = "SELECT data FROM events WHERE kind = 'ask.closed'";
    let data: String = tx.query_row(sql, [], |row| row.get(0)).unwrap();
    tx.commit().unwrap();
    let data: serde_json::Value = serde_json::from_str(&data).unwrap();
    assert_eq!(data["question"], "Send draft 2?");
    assert_eq!(data["label"], "Don't send it");
    assert_eq!(data["answer"], json!({ "option": "B" }));
}

#[test]
fn resolving_a_case_drops_its_queued_wakes() {
    let mut host = Host::new();
    let routed = host.route(&kuma("e1", "monitor.down", 12), None, 1_000);
    let delivery = single(&routed);
    let tx = host.store.begin().unwrap();
    cases::resolve(&tx, delivery.case.unwrap(), "owner", 1_001).unwrap();
    tx.commit().unwrap();
    assert_eq!(host.wake_status(delivery.wake.unwrap()), "dropped");
    assert!(host.start_next(1_002).is_none());
}

#[test]
fn the_scheduler_starts_the_most_urgent_first_within_the_hosts_cap() {
    let mut host = Host::with_concierge();
    host.route(&ticket("t1", 481, "a@example.org"), Some("email"), 1_000);
    host.route(&ticket("t2", 482, "b@example.org"), Some("email"), 1_001);
    host.route(&kuma("e1", "monitor.down", 12), None, 1_002);
    let first = host.start_next(2_000).unwrap();
    assert_eq!(first.bot, "sentinel", "urgent before normal");
    let second = host.start_next(2_001).unwrap();
    assert_eq!(second.bot, "concierge");
    assert!(host.start_next(2_002).is_none(), "max_wakes is 2");
    host.finish(first.wake, Outcome::Done, 2_003);
    assert!(
        host.start_next(2_004).is_none(),
        "concierge runs one wake at a time"
    );
    host.finish(second.wake, Outcome::Done, 2_005);
    assert_eq!(host.start_next(2_006).unwrap().bot, "concierge");
}

#[test]
fn the_governor_can_hold_back_a_priority() {
    let mut host = Host::with_concierge();
    host.route(&ticket("t1", 481, "a@example.org"), Some("email"), 1_000);
    host.route(&kuma("e1", "monitor.down", 12), None, 1_001);
    let only_urgent = |p: Priority| p == Priority::Urgent;
    assert_eq!(
        host.start_next_if(&only_urgent, 2_000).unwrap().bot,
        "sentinel"
    );
    assert!(host.start_next_if(&only_urgent, 2_001).is_none());
}

#[test]
fn a_paused_bot_does_not_start_until_resumed() {
    let mut host = Host::new();
    let tx = host.store.begin().unwrap();
    wakes::set_paused(&tx, "sentinel", true, 1).unwrap();
    tx.commit().unwrap();
    host.route(&kuma("e1", "monitor.down", 12), None, 1_000);
    assert!(host.start_next(1_001).is_none());
    let tx = host.store.begin().unwrap();
    wakes::set_paused(&tx, "sentinel", false, 1_002).unwrap();
    tx.commit().unwrap();
    assert!(host.start_next(1_003).is_some());
}

#[test]
fn wakes_per_hour_limits_everything_but_urgent() {
    let mut host = Host::with(|root| {
        fs::write(
            root.join("bots/sentinel/watches.json"),
            r#"[{ "id": "any", "on": { "connector": "kuma" },
                  "priority": "normal", "prompt": "p" }]"#,
        )
        .unwrap();
        let bot = root.join("bots/sentinel/bot.json");
        let text = fs::read_to_string(&bot)
            .unwrap()
            .replace(r#""wakes_per_hour": 12"#, r#""wakes_per_hour": 2"#);
        fs::write(bot, text).unwrap();
    });
    let mut now = 1_000;
    for monitor in 1..=3 {
        host.route(
            &kuma(&format!("e{monitor}"), "monitor.down", monitor),
            None,
            now,
        );
    }
    for _ in 0..2 {
        let wake = host.start_next(now).unwrap();
        host.finish(wake.wake, Outcome::Done, now + 1);
        now += MINUTE;
    }
    assert!(host.start_next(now).is_none(), "two in the last hour");
    let owner = owner_message("m1", Some("sentinel"), "codescope:chat/9", "now please");
    host.route(&owner, Some("codescope"), now);
    let urgent = host.start_next(now).unwrap();
    assert_eq!(urgent.priority, Priority::Urgent, "urgent passes the limit");
    host.finish(urgent.wake, Outcome::Done, now + 1);
    assert!(host.start_next(now + 2).is_none());
    assert!(
        host.start_next(now + HOUR + 1).is_some(),
        "the hour moved on"
    );
}

#[test]
fn a_failed_wake_runs_once_more_then_the_host_asks() {
    let mut host = Host::new();
    let routed = host.route(&kuma("e1", "monitor.down", 12), None, 1_000);
    let case = single(&routed).case.unwrap();
    let first = host.start_next(1_001).unwrap();
    host.finish(first.wake, Outcome::Failed("exit 1".into()), 1_002);
    let retry = host.start_next(1_003).unwrap();
    assert_eq!(retry.wake, first.wake);
    assert_eq!(retry.attempt, 2);
    assert_eq!(retry.events, first.events, "the retry keeps its events");
    host.finish(retry.wake, Outcome::Failed("exit 1".into()), 1_004);
    assert_eq!(host.wake_status(first.wake), "failed");
    assert_eq!(host.case(case).status, CaseStatus::NeedsYou);
    let asks = cases::open_asks(host.store.conn(), case).unwrap();
    assert_eq!(asks.len(), 1);
    let asker: String = host
        .store
        .conn()
        .query_row("SELECT asker FROM asks WHERE id = ?1", [asks[0]], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(asker, "host");
    let tx = host.store.begin().unwrap();
    cases::answer_ask(
        &tx,
        asks[0],
        &Answer::Option("A".into()),
        "codescope",
        1_005,
    )
    .unwrap();
    tx.commit().unwrap();
    let again = host.start_next(1_006).unwrap();
    assert_eq!(again.bot, "sentinel");
    assert_eq!(again.wake, first.wake, "the failed wake runs again");
    assert!(
        first.events.iter().all(|e| again.events.contains(e)),
        "with the events it never handled"
    );
    assert_eq!(
        again.events.len(),
        first.events.len() + 1,
        "and the owner's answer"
    );
}

#[test]
fn leaving_a_failed_case_alone_wakes_nothing() {
    let mut host = Host::new();
    host.route(&kuma("e1", "monitor.down", 12), None, 1_000);
    let first = host.start_next(1_001).unwrap();
    host.finish(first.wake, Outcome::Failed("x".into()), 1_002);
    let retry = host.start_next(1_003).unwrap();
    host.finish(retry.wake, Outcome::Failed("x".into()), 1_004);
    let ask = cases::open_asks(host.store.conn(), first.case).unwrap()[0];
    let tx = host.store.begin().unwrap();
    cases::answer_ask(&tx, ask, &Answer::Option("B".into()), "codescope", 1_005).unwrap();
    tx.commit().unwrap();
    assert!(host.start_next(1_006).is_none());
}

#[test]
fn a_killed_host_requeues_its_running_wakes_with_their_events() {
    let mut host = Host::new();
    host.route(&kuma("e1", "monitor.down", 12), None, 1_000);
    let running = host.start_next(1_001).unwrap();
    let during = host.route(&kuma("e2", "monitor.down", 12), None, 1_002);
    let queued = single(&during).wake.unwrap();
    let tx = host.store.begin().unwrap();
    let interrupted = wakes::recover(&tx, 5_000).unwrap();
    tx.commit().unwrap();
    assert_eq!(interrupted, vec![running.wake]);
    assert_eq!(host.wake_status(queued), "dropped", "taken over");
    let resumed = host.start_next(5_001).unwrap();
    assert_eq!(resumed.wake, running.wake);
    assert_eq!(resumed.attempt, 2);
    assert_eq!(
        resumed.events.len(),
        2,
        "its own event and the one that came in meanwhile"
    );
    assert!(host.log_kinds().contains(&"wake.interrupted".to_string()));
}

#[test]
fn the_database_survives_a_restart_mid_wake() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("host.db");
    let repo_dir = tempfile::tempdir().unwrap();
    write_repo(repo_dir.path());
    let repo = Repo::load(repo_dir.path()).unwrap();
    let wake = {
        let mut store = Store::open(&path).unwrap();
        let tx = store.begin().unwrap();
        router::route(&tx, &repo, &kuma("e1", "monitor.down", 12), None, 1_000).unwrap();
        let started = wakes::start_next(&tx, &repo, &|_| true, 1_001)
            .unwrap()
            .unwrap();
        tx.commit().unwrap();
        started.wake
    };
    let mut store = Store::open(&path).unwrap();
    let tx = store.begin().unwrap();
    assert_eq!(wakes::recover(&tx, 2_000).unwrap(), vec![wake]);
    let resumed = wakes::start_next(&tx, &repo, &|_| true, 2_001)
        .unwrap()
        .unwrap();
    assert_eq!(resumed.wake, wake);
}

#[test]
fn every_change_reaches_the_log_in_order() {
    let mut host = Host::new();
    host.route(&kuma("e1", "monitor.down", 12), None, 1_000);
    let wake = host.start_next(1_001).unwrap();
    host.finish(wake.wake, Outcome::Done, 1_002);
    let entries = log_after(host.store.conn(), 0, 100).unwrap();
    let seqs: Vec<i64> = entries.iter().map(|e| e.seq).collect();
    assert!(seqs.windows(2).all(|w| w[0] < w[1]));
    let kinds: Vec<&str> = entries.iter().map(|e| e.kind.as_str()).collect();
    let position = |kind: &str| kinds.iter().position(|k| *k == kind).unwrap();
    assert!(position("event.received") < position("case.opened"));
    assert!(position("case.opened") < position("wake.queued"));
    assert!(position("wake.queued") < position("wake.started"));
    assert!(position("wake.started") < position("wake.finished"));
    assert_eq!(entries[position("case.opened")].data["case"], "c_1");
    assert_eq!(
        entries[position("wake.started")].data["house_rules"],
        crate::instructions::house_rules_version()
    );
}

#[test]
fn a_wake_on_a_case_resolved_under_it_is_not_retried_and_never_sticks() {
    let mut host = Host::new();
    let routed = host.route(&kuma("e1", "monitor.down", 12), None, 1_000);
    let case = single(&routed).case.unwrap();
    let wake = host.start_next(1_001).unwrap();
    let tx = host.store.begin().unwrap();
    cases::resolve(&tx, case, "owner", 1_002).unwrap();
    tx.commit().unwrap();
    host.finish(wake.wake, Outcome::Failed("backend down".into()), 1_003);
    assert_eq!(host.wake_status(wake.wake), "failed");
    assert!(
        cases::open_asks(host.store.conn(), case)
            .unwrap()
            .is_empty()
    );
    assert!(host.start_next(1_004).is_none());
    let other = host.route(&kuma("e2", "monitor.down", 13), None, 1_005);
    let next = host.start_next(1_006).unwrap();
    assert_eq!(
        Some(next.case),
        single(&other).case,
        "the bot is free for other cases"
    );
}

#[test]
fn a_wake_left_running_on_a_resolved_case_is_dropped_at_start() {
    let mut host = Host::new();
    let routed = host.route(&kuma("e1", "monitor.down", 12), None, 1_000);
    let case = single(&routed).case.unwrap();
    let wake = host.start_next(1_001).unwrap();
    let tx = host.store.begin().unwrap();
    cases::resolve(&tx, case, "owner", 1_002).unwrap();
    wakes::recover(&tx, 2_000).unwrap();
    tx.commit().unwrap();
    assert_eq!(host.wake_status(wake.wake), "dropped");
    assert!(host.start_next(2_001).is_none());
}

#[test]
fn an_ask_opened_after_an_event_came_in_still_holds_it() {
    let mut host = Host::with_concierge();
    let routed = host.route(
        &ticket("t1", 481, "customer@example.org"),
        Some("email"),
        1_000,
    );
    let case = single(&routed).case.unwrap();
    let first = host.start_next(1_001).unwrap();
    let mut reply = ticket("t2", 481, "customer@example.org");
    reply.kind = "ticket.customer_reply".into();
    host.route(&reply, Some("email"), 1_002);
    let tx = host.store.begin().unwrap();
    let ask = cases::open_ask(
        &tx,
        &NewAsk {
            case,
            asker: Asker::Bot("concierge"),
            question: "Send this reply?",
            options: vec![option("A"), option("B")],
            expires_at: None,
            on_expiry: None,
        },
        1_003,
    )
    .unwrap();
    wakes::finish(&tx, first.wake, &Outcome::Done, 1_004).unwrap();
    tx.commit().unwrap();
    assert!(
        host.start_next(1_005).is_none(),
        "the reply waits for the answer"
    );
    let tx = host.store.begin().unwrap();
    cases::answer_ask(&tx, ask, &Answer::Option("A".into()), "codescope", 1_006).unwrap();
    tx.commit().unwrap();
    let next = host.start_next(1_007).unwrap();
    assert_eq!(next.events.len(), 2, "the held reply and the answer");
}

#[test]
fn the_owner_still_reaches_a_bot_whose_ask_is_open() {
    let mut host = Host::with_concierge();
    let routed = host.route(
        &ticket("t1", 481, "customer@example.org"),
        Some("email"),
        1_000,
    );
    let case = single(&routed).case.unwrap();
    let first = host.start_next(1_001).unwrap();
    let mut reply = ticket("t2", 481, "customer@example.org");
    reply.kind = "ticket.customer_reply".into();
    host.route(&reply, Some("email"), 1_002);
    let tx = host.store.begin().unwrap();
    cases::open_ask(
        &tx,
        &NewAsk {
            case,
            asker: Asker::Bot("concierge"),
            question: "Send this reply?",
            options: vec![option("A")],
            expires_at: None,
            on_expiry: None,
        },
        1_003,
    )
    .unwrap();
    wakes::finish(&tx, first.wake, &Outcome::Done, 1_004).unwrap();
    tx.commit().unwrap();
    host.route(
        &owner_message(
            "m1",
            None,
            &codescope_subject(case),
            "Wait, check the invoice first",
        ),
        Some("codescope"),
        1_005,
    );
    let next = host.start_next(1_006).unwrap();
    assert_eq!(next.case, case);
    assert_eq!(
        next.events.len(),
        2,
        "the owner's message and the reply it came with"
    );
}

#[test]
fn leaving_a_failed_case_wakes_the_bot_for_what_came_in_meanwhile_only() {
    let mut host = Host::with_concierge();
    let routed = host.route(
        &ticket("t1", 481, "customer@example.org"),
        Some("email"),
        1_000,
    );
    let case = single(&routed).case.unwrap();
    let first = host.start_next(1_001).unwrap();
    host.finish(first.wake, Outcome::Failed("x".into()), 1_002);
    let retry = host.start_next(1_003).unwrap();
    host.finish(retry.wake, Outcome::Failed("x".into()), 1_004);
    let mut reply = ticket("t2", 481, "customer@example.org");
    reply.kind = "ticket.customer_reply".into();
    let held = host.route(&reply, Some("email"), 1_005);
    assert_eq!(single(&held).wake, None, "held by the host's ask");
    let ask = cases::open_asks(host.store.conn(), case).unwrap()[0];
    let tx = host.store.begin().unwrap();
    cases::answer_ask(&tx, ask, &Answer::Option("B".into()), "codescope", 1_006).unwrap();
    tx.commit().unwrap();
    let next = host.start_next(1_007).unwrap();
    assert_ne!(next.wake, first.wake, "the failed wake stays left");
    assert_eq!(
        next.events.len(),
        1,
        "only the reply that came in meanwhile"
    );
}

#[test]
fn a_host_restart_does_not_use_up_the_retry() {
    let mut host = Host::new();
    host.route(&kuma("e1", "monitor.down", 12), None, 1_000);
    let first = host.start_next(1_001).unwrap();
    let tx = host.store.begin().unwrap();
    wakes::recover(&tx, 2_000).unwrap();
    tx.commit().unwrap();
    let resumed = host.start_next(2_001).unwrap();
    host.finish(resumed.wake, Outcome::Failed("exit 1".into()), 2_002);
    assert_eq!(
        host.wake_status(first.wake),
        "queued",
        "one failure still retries"
    );
}

#[test]
fn an_owner_message_on_a_case_reaches_the_bot_that_holds_it() {
    let mut host = Host::with_concierge();
    let routed = host.route(
        &ticket("t1", 481, "customer@example.org"),
        Some("email"),
        1_000,
    );
    let case = single(&routed).case.unwrap();
    let on_case = host.route(
        &owner_message("m1", None, &codescope_subject(case), "Offer a refund"),
        Some("codescope"),
        1_001,
    );
    let delivery = single(&on_case);
    assert_eq!(delivery.bot, "concierge", "not the default bot");
    assert_eq!(delivery.how, How::Joined);
    assert_eq!(delivery.case, Some(case));
}

#[test]
fn an_owner_message_to_an_unknown_bot_lands_on_the_host_case() {
    let mut host = Host::new();
    let routed = host.route(
        &owner_message("m1", Some("sentnel"), "codescope:chat/1", "status?"),
        Some("codescope"),
        1_000,
    );
    let Routed::Unmatched { case, .. } = routed else {
        panic!("{routed:?}")
    };
    assert_eq!(host.case(case).kind, CaseKind::Host);
    let on_host_case = host.route(
        &owner_message("m2", None, &codescope_subject(case), "hello?"),
        Some("codescope"),
        1_001,
    );
    assert!(matches!(on_host_case, Routed::Unmatched { case: c, .. } if c == case));
}

#[test]
fn reopening_leaves_a_subject_a_newer_case_holds() {
    let mut host = Host::with(|root| {
        fs::write(
            root.join("bots/sentinel/watches.json"),
            r#"[{ "id": "down", "on": { "connector": "kuma", "kind": "monitor.down" },
                  "reopen_within": "10m", "priority": "urgent", "prompt": "p" }]"#,
        )
        .unwrap();
    });
    let first = host.route(&kuma("e1", "monitor.down", 12), None, 0);
    let old = single(&first).case.unwrap();
    let tx = host.store.begin().unwrap();
    cases::resolve(&tx, old, "owner", 1_000).unwrap();
    tx.commit().unwrap();
    let later = host.route(&kuma("e2", "monitor.down", 12), None, 1_000 + 30 * MINUTE);
    let newer = single(&later).case.unwrap();
    assert_ne!(newer, old);
    let message = owner_message(
        "m1",
        Some("sentinel"),
        &codescope_subject(old),
        "why again?",
    );
    let reopened = host.route(&message, Some("codescope"), 1_000 + HOUR);
    assert_eq!(single(&reopened).how, How::Reopened);
    let next = host.route(&kuma("e3", "monitor.down", 12), None, 1_000 + 2 * HOUR);
    assert_eq!(
        single(&next).case,
        Some(newer),
        "the monitor stays with the newer case"
    );
    let holders: i64 = host
        .store
        .conn()
        .query_row(
            "SELECT COUNT(*) FROM case_subjects
             WHERE subject = 'kuma:monitor/12' AND until IS NULL",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(holders, 1);
}

#[test]
fn a_bot_cannot_ask_on_a_case_it_does_not_hold() {
    let mut host = Host::with_concierge();
    let routed = host.route(&kuma("e1", "monitor.down", 12), None, 1_000);
    let sentinels = delivered(&routed)
        .iter()
        .find(|d| d.bot == "sentinel")
        .unwrap();
    let tx = host.store.begin().unwrap();
    let error = cases::open_ask(
        &tx,
        &NewAsk {
            case: sentinels.case.unwrap(),
            asker: Asker::Bot("concierge"),
            question: "Mine now?",
            options: vec![option("A")],
            expires_at: None,
            on_expiry: None,
        },
        1_001,
    )
    .unwrap_err();
    assert!(error.to_string().contains("cannot ask"), "{error}");
}

#[test]
fn every_wake_that_ends_says_so_in_the_log() {
    let mut host = Host::new();
    let routed = host.route(&kuma("e1", "monitor.down", 12), None, 1_000);
    let queued = single(&routed).wake.unwrap();
    let tx = host.store.begin().unwrap();
    cases::resolve(&tx, single(&routed).case.unwrap(), "owner", 1_001).unwrap();
    tx.commit().unwrap();
    let entries = log_after(host.store.conn(), 0, 1_000).unwrap();
    let ended = entries
        .iter()
        .find(|e| e.kind == "wake.finished" && e.data["wake"] == format!("w_{queued}"))
        .expect("a dropped wake is logged");
    assert_eq!(ended.data["dropped"], true);
}

#[test]
fn a_retry_is_logged_as_queued_again() {
    let mut host = Host::new();
    host.route(&kuma("e1", "monitor.down", 12), None, 1_000);
    let first = host.start_next(1_001).unwrap();
    host.finish(first.wake, Outcome::Failed("x".into()), 1_002);
    let entries = log_after(host.store.conn(), 0, 1_000).unwrap();
    let kinds: Vec<&str> = entries.iter().map(|e| e.kind.as_str()).collect();
    assert_eq!(kinds.iter().filter(|k| **k == "wake.queued").count(), 2);
    let finished = entries.iter().find(|e| e.kind == "wake.finished").unwrap();
    assert_eq!(finished.data["retrying"], true);
}

#[test]
fn pausing_twice_logs_once_and_resuming_a_running_bot_logs_nothing() {
    let mut host = Host::new();
    let tx = host.store.begin().unwrap();
    wakes::set_paused(&tx, "sentinel", false, 1).unwrap();
    wakes::set_paused(&tx, "sentinel", true, 2).unwrap();
    wakes::set_paused(&tx, "sentinel", true, 3).unwrap();
    tx.commit().unwrap();
    let changes = host
        .log_kinds()
        .iter()
        .filter(|k| *k == "bot.changed")
        .count();
    assert_eq!(changes, 1);
}

#[test]
fn a_stored_value_this_host_does_not_know_is_an_error() {
    let mut host = Host::new();
    let routed = host.route(&kuma("e1", "monitor.down", 12), None, 1_000);
    let case = single(&routed).case.unwrap();
    host.store
        .conn()
        .execute("UPDATE cases SET kind = 'project' WHERE id = ?1", [case])
        .unwrap();
    let error = cases::get(host.store.conn(), case).unwrap_err();
    assert!(error.to_string().contains("\"project\""), "{error}");
}
