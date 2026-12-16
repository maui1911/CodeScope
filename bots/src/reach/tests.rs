use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex};

use codescope_bots_proto::AskOption;

use super::*;
use crate::cases::{self, Answer, Asker, NewAsk, NewCase};
use crate::config::Repo;
use crate::config::tests::write_repo;
use crate::db::Db;
use crate::time::{DAY, HOUR, MINUTE};

const PHONE: &str = "phone";

fn reach(text: &str) -> Reach {
    serde_json::from_str(text).unwrap()
}

/// 2026-12-15 at `hour`:`minute` UTC.
fn at(hour: i64, minute: i64) -> Millis {
    let day = "2026-12-15T00:00:00Z".parse::<jiff::Timestamp>().unwrap().as_millisecond();
    day + hour * HOUR + minute * MINUTE
}

#[test]
fn an_ask_waits_on_each_channel_that_is_there_before_the_next() {
    let three = reach(
        r#"{ "order": ["codescope", "telegram", "phone"],
             "escalate_after": { "urgent": "5m", "normal": "4h" } }"#,
    );
    let on = |served: &[&str], priority| due(&three, served, PHONE, priority, 0);
    // Nothing serves telegram, so it costs no wait.
    assert_eq!(on(&[PHONE], Priority::Urgent), Some(5 * MINUTE));
    assert_eq!(on(&["telegram", PHONE], Priority::Urgent), Some(10 * MINUTE));
    assert_eq!(on(&[PHONE], Priority::Normal), Some(4 * HOUR));
    assert_eq!(on(&[PHONE], Priority::Background), None, "it names no wait, so it stays");
    assert_eq!(due(&three, &[PHONE], "signal", Priority::Urgent, 0), None);
    // First in the order is told at once, whatever the wait.
    let first = reach(r#"{ "order": ["phone", "codescope"] }"#);
    assert_eq!(due(&first, &[PHONE], PHONE, Priority::Background, 7), Some(7));
    assert_eq!(due(&Reach::default(), &[PHONE], PHONE, Priority::Urgent, 0), None);
    let twice = reach(
        r#"{ "order": ["codescope", "codescope", "phone"], "escalate_after": { "urgent": "5m" } }"#,
    );
    assert_eq!(due(&twice, &[PHONE], PHONE, Priority::Urgent, 0), Some(5 * MINUTE));
}

#[test]
fn quiet_hours_run_over_midnight_on_their_own_clock_and_let_the_excepted_through() {
    let quiet: Quiet = serde_json::from_str(
        r#"{ "from": "22:30", "to": "07:00", "except": "urgent", "tz": "Europe/Amsterdam" }"#,
    )
    .unwrap();
    // Amsterdam is an hour ahead of UTC in December.
    for (now, held) in [
        (at(21, 29), false),
        (at(21, 30), true),
        (at(23, 30), true),
        (at(0, 0), true),
        (at(5, 59), true),
        (at(6, 0), false),
        (at(12, 0), false),
    ] {
        assert_eq!(quiet.holds(now).unwrap(), held, "{}", crate::time::rfc3339(now));
        assert_eq!(quiet.keeps(Priority::Normal, now).unwrap(), held);
        assert!(!quiet.keeps(Priority::Urgent, now).unwrap());
    }
    let nap = Quiet { from: "12:00".into(), to: "13:00".into(), except: None, tz: utc() };
    assert!(nap.keeps(Priority::Urgent, at(12, 0)).unwrap());
    assert!(!nap.holds(at(13, 0)).unwrap());
    let support = Quiet { except: Some(Priority::Normal), ..nap };
    assert!(!support.keeps(Priority::Urgent, at(12, 0)).unwrap(), "more urgent gets through too");
    assert!(support.keeps(Priority::Background, at(12, 0)).unwrap());
}

#[test]
fn quiet_hours_in_a_zone_nobody_knows_are_refused_with_the_file() {
    let dir = tempfile::tempdir().unwrap();
    write_repo(dir.path());
    let owner = r#"{ "reach": { "quiet": { "from": "22:30", "to": "07:00", "tz": "Mars" } } }"#;
    std::fs::write(dir.path().join("owner.json"), owner).unwrap();
    let error = format!("{:#}", Repo::load(dir.path()).unwrap_err());
    assert!(error.contains("owner.json: reach.quiet.tz") && error.contains("Mars"), "{error}");
}

fn utc() -> Option<String> {
    Some("UTC".into())
}

#[derive(Default)]
struct Fake {
    heard: Mutex<Vec<String>>,
    nobody: AtomicBool,
    down: AtomicBool,
    /// How long telling takes, on this clock.
    slow: Option<(Arc<AtomicI64>, Millis)>,
}

impl Fake {
    fn heard(&self) -> Vec<String> {
        std::mem::take(&mut self.heard.lock().unwrap())
    }

    fn hear(&self, said: String) -> Result<()> {
        anyhow::ensure!(!self.down.load(Ordering::SeqCst), "the line is down");
        self.heard.lock().unwrap().push(said);
        Ok(())
    }
}

impl Channel for Fake {
    fn name(&self) -> &'static str {
        PHONE
    }

    async fn ready(&self) -> Result<bool> {
        Ok(!self.nobody.load(Ordering::SeqCst))
    }

    async fn tell(&self, notice: &Notice) -> Result<()> {
        if let Some((clock, took)) = &self.slow {
            clock.fetch_add(*took, Ordering::SeqCst);
        }
        self.hear(format!("{} asks: {}", notice.asker, notice.question))
    }

    async fn over(&self, ask: i64) -> Result<()> {
        self.hear(format!("{} is over", ask_ref(ask)))
    }
}

struct Host {
    _dir: tempfile::TempDir,
    state: AppState,
    clock: Arc<AtomicI64>,
    phone: Fake,
}

impl Host {
    /// A host whose reach is the desk, then the phone, quiet from 22:30 to 07:00 but for urgent.
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("repo");
        std::fs::create_dir_all(&root).unwrap();
        write_repo(&root);
        let owner = r#"{ "reach": { "order": ["codescope", "phone"],
            "escalate_after": { "urgent": "5m", "normal": "4h" },
            "quiet": { "from": "22:30", "to": "07:00", "except": "urgent", "tz": "UTC" } } }"#;
        std::fs::write(root.join("owner.json"), owner).unwrap();
        let db = Db::open(&dir.path().join("host.db")).unwrap();
        let clock = Arc::new(AtomicI64::new(at(12, 0)));
        let reading = clock.clone();
        let now = Arc::new(move || reading.load(Ordering::SeqCst));
        let state = AppState::new(db, Repo::load(&root).unwrap(), now);
        Host { _dir: dir, state, clock, phone: Fake::default() }
    }

    async fn ask(&self, question: &'static str, priority: Priority) -> i64 {
        let now = self.state.now();
        let made = self.state.db.write(move |tx| {
            let case = NewCase {
                bot: "sentinel",
                kind: codescope_bots_proto::CaseKind::Incident,
                title: question,
                priority,
                subject: question,
                follows: None,
            };
            let case = cases::open(tx, &case, now)?;
            let option = AskOption {
                key: "A".into(),
                label: "Yes".into(),
                detail: String::new(),
                recommended: false,
            };
            let ask = NewAsk {
                case,
                asker: Asker::Bot("sentinel"),
                question,
                options: vec![option],
                expires_at: None,
                on_expiry: None,
            };
            cases::open_ask(tx, &ask, now)
        });
        made.await.unwrap()
    }

    async fn at(&self, now: Millis) -> Vec<String> {
        self.clock.store(now, Ordering::SeqCst);
        round(&self.state, &[PHONE], &self.phone).await.unwrap();
        self.phone.heard()
    }
}

#[tokio::test]
async fn an_ask_the_desk_left_goes_to_the_phone_once_and_is_taken_back_when_it_closes() {
    let host = Host::new();
    let ask = host.ask("Restart api?", Priority::Urgent).await;
    assert!(host.at(at(12, 4)).await.is_empty(), "it waits at the desk first");
    assert_eq!(host.at(at(12, 5)).await, ["sentinel asks: Restart api?"]);
    assert!(host.at(at(12, 6)).await.is_empty(), "once");
    let now = host.state.now();
    let answered = host.state.db.write(move |tx| {
        cases::answer_ask(tx, ask, &Answer::Option("A".into()), "codescope:d_1", now)
    });
    answered.await.unwrap();
    assert_eq!(host.at(at(12, 7)).await, [format!("{} is over", ask_ref(ask))]);
    assert!(host.at(at(12, 8)).await.is_empty());
    let log = host.state.db.read(|conn| store::log_after(conn, 0, 500)).await.unwrap();
    assert_eq!(log.iter().filter(|entry| entry.kind == "ask.told").count(), 1);
}

#[tokio::test]
async fn an_ask_answered_at_the_desk_in_time_never_reaches_the_phone() {
    let host = Host::new();
    let ask = host.ask("Restart api?", Priority::Urgent).await;
    let now = host.state.now();
    let answered = host.state.db.write(move |tx| {
        cases::answer_ask(tx, ask, &Answer::Text("No".into()), "codescope:d_1", now)
    });
    answered.await.unwrap();
    assert!(host.at(at(13, 0)).await.is_empty());
}

#[tokio::test]
async fn quiet_hours_hold_an_ask_until_they_end_and_the_most_urgent_goes_first() {
    let host = Host::new();
    host.clock.store(at(19, 0), Ordering::SeqCst);
    host.ask("Reply to Ann?", Priority::Normal).await;
    host.ask("Tidy up?", Priority::Background).await;
    assert!(host.at(at(23, 0)).await.is_empty());
    host.ask("Restart api?", Priority::Urgent).await;
    assert_eq!(host.at(at(23, 5)).await, ["sentinel asks: Restart api?"]);
    host.ask("Restart web?", Priority::Urgent).await;
    let morning = host.at(at(7, 0) + DAY).await;
    assert_eq!(morning, ["sentinel asks: Restart web?", "sentinel asks: Reply to Ann?"]);
}

#[tokio::test]
async fn quiet_hours_that_begin_during_a_round_hold_the_rest_of_it() {
    let mut host = Host::new();
    host.ask("Reply to Ann?", Priority::Normal).await;
    host.ask("Reply to Bob?", Priority::Normal).await;
    host.phone.slow = Some((host.clock.clone(), 2 * MINUTE));
    assert_eq!(host.at(at(22, 29)).await, ["sentinel asks: Reply to Ann?"]);
    assert_eq!(host.at(at(7, 0) + DAY).await, ["sentinel asks: Reply to Bob?"]);
}

#[tokio::test]
async fn a_channel_that_is_down_or_has_nobody_keeps_what_is_due_for_later() {
    let host = Host::new();
    host.ask("Restart api?", Priority::Urgent).await;
    host.phone.nobody.store(true, Ordering::SeqCst);
    assert!(host.at(at(12, 5)).await.is_empty());
    host.phone.nobody.store(false, Ordering::SeqCst);
    host.phone.down.store(true, Ordering::SeqCst);
    assert!(round(&host.state, &[PHONE], &host.phone).await.is_err());
    host.phone.down.store(false, Ordering::SeqCst);
    assert_eq!(host.at(at(12, 6)).await, ["sentinel asks: Restart api?"]);
}
