use std::net::SocketAddr;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, Request, StatusCode};
use axum::routing::get;
use tempfile::TempDir;
use tower::ServiceExt;

use super::*;
use crate::config::tests::write_repo;
use crate::connectors::Connector;
use crate::db::Db;
use crate::hooks::{self, Hooks};
use crate::time::DAY;

const BEAT_DOWN: &str = r#"{
  "heartbeat": { "monitorID": 12, "status": 0, "time": "2026-12-11 10:00:00.123",
                 "msg": "connect ECONNREFUSED 10.0.0.7:443", "ping": null, "duration": 60,
                 "retries": 0, "important": true, "response": "<html>secret page</html>",
                 "localDateTime": "2026-12-11 11:00:00", "timezone": "Europe/Amsterdam" },
  "monitor": { "id": 12, "name": "web-1 https", "url": "https://web-1.example.com",
               "hostname": null, "port": null, "type": "http", "interval": 60,
               "notificationIDList": { "1": true } },
  "msg": "[web-1 https] [🔴 Down] connect ECONNREFUSED 10.0.0.7:443"
}"#;

const BEAT_UP: &str = r#"{
  "heartbeat": { "monitorID": 12, "status": 1, "time": "2026-12-11 10:05:00.456",
                 "msg": "200 - OK", "lastDownTime": "2026-12-11 10:00:00.123" },
  "monitor": { "id": 12, "name": "web-1 https", "url": "https://web-1.example.com",
               "type": "http" },
  "msg": "[web-1 https] [✅ Up] 200 - OK"
}"#;

const CERT: &str = "[web-1 https][https://web-1.example.com] server certificate web-1.example.com \
                    will expire in 7 days";

const METRICS: &str = concat!(
    "# HELP monitor_status Monitor Status (1 = UP, 0= DOWN, 2= PENDING, 3= MAINTENANCE)\n",
    "# TYPE monitor_status gauge\n",
    r#"monitor_status{env="prod",monitor_id="12",monitor_name="web-1 https","#,
    r#"monitor_type="http",monitor_url="https://web-1.example.com","#,
    r#"monitor_hostname="null",monitor_port="null"} 1"#,
    "\n",
    r#"monitor_status{monitor_id="13",monitor_name="db \"primary\", eu",monitor_type="port","#,
    r#"monitor_url="https://",monitor_hostname="db-1",monitor_port="5432"} 0"#,
    "\n",
    r#"monitor_status{monitor_id="14",monitor_name="queue",monitor_type="push"} 2"#,
    "\n",
    r#"monitor_status{monitor_name="no id"} 0"#,
    "\n",
    "# HELP monitor_cert_days_remaining The number of days remaining until the certificate \
     expires\n",
    r#"monitor_cert_days_remaining{monitor_id="12",monitor_name="web-1 https"} 7"#,
    "\n",
    r#"monitor_response_time{monitor_id="12",monitor_name="web-1 https"} 31"#,
    "\n",
);

#[test]
fn a_beat_down_is_its_monitors_event_without_kumas_response_body() {
    let Posted::Beat(draft) = read("kuma", BEAT_DOWN.as_bytes(), 0).unwrap() else {
        panic!()
    };
    assert_eq!(draft.once, Once::Sent);
    let event = draft.event;
    assert_eq!(event.id, "monitor/12/0/2026-12-11 10:00:00.123");
    assert_eq!(event.kind, "monitor.down");
    assert_eq!(event.subject, "kuma:monitor/12");
    assert_eq!(event.title, "web-1 https is down");
    assert_eq!(event.occurred_at, "2026-12-11T10:00:00.123Z");
    assert_eq!(
        event.body,
        "connect ECONNREFUSED 10.0.0.7:443\n\nhttp check of https://web-1.example.com"
    );
    assert_eq!(event.data["monitor"]["interval"], 60);
    assert_eq!(event.data["heartbeat"]["timezone"], "Europe/Amsterdam");
    assert!(event.data["heartbeat"].get("response").is_none());
    assert!(event.data["monitor"].get("notificationIDList").is_none());
    let Posted::Beat(up) = read("kuma", BEAT_UP.as_bytes(), 0).unwrap() else { panic!() };
    assert_eq!(up.event.kind, "monitor.up");
    assert_eq!(up.event.id, "monitor/12/1/2026-12-11 10:05:00.456");
    assert_eq!(up.event.data["heartbeat"]["lastDownTime"], "2026-12-11 10:00:00.123");
}

#[test]
fn what_is_no_beat_is_a_message_and_nothing_is_dropped() {
    let test = br#"{ "heartbeat": null, "monitor": null, "msg": "Ops Kuma Testing" }"#;
    let Posted::Message(draft) = read("kuma", test, 5).unwrap() else { panic!() };
    assert_eq!(draft.event.kind, "kuma.message");
    assert_eq!(draft.event.subject, "kuma:message");
    assert_eq!(draft.event.title, "Ops Kuma Testing");
    assert!(matches!(draft.once, Once::Body(_)));
    let pending = br#"{ "heartbeat": { "status": 2 }, "monitor": { "id": 3 }, "msg": "p" }"#;
    assert!(matches!(read("kuma", pending, 0).unwrap(), Posted::Message(_)));
    let empty = read("kuma", b"{}", 0).unwrap();
    let Posted::Message(draft) = empty else { panic!() };
    assert_eq!(draft.event.title, "A message from Uptime Kuma");
    assert!(read("kuma", b"<html>", 0).unwrap_err().contains("no JSON"));
    let no_id = br#"{ "heartbeat": { "status": 0 }, "monitor": { "name": "x" } }"#;
    assert!(read("kuma", no_id, 0).unwrap_err().contains("no numeric id"));
}

#[test]
fn a_certificate_warning_is_read_in_both_wordings() {
    let cert = cert(CERT).unwrap();
    assert_eq!(cert.monitor, "web-1 https");
    assert_eq!(cert.url, "https://web-1.example.com");
    assert_eq!(cert.days, 7);
    let old = "[a][https://a.example] server certificate a.example will be expired in 21 days";
    assert_eq!(super::cert(old).unwrap().days, 21);
    for not in ["Ops Kuma Testing", "[a][b] certificate will expire in soon days", "[a] x"] {
        assert_eq!(super::cert(not), None, "{not}");
    }
}

#[test]
fn a_certificate_warning_finds_its_monitor_by_name_or_stays_a_message() {
    let monitors = parse(METRICS);
    let body = format!(r#"{{ "heartbeat": null, "monitor": null, "msg": "{CERT}" }}"#);
    let Posted::Cert(cert) = read("kuma", body.as_bytes(), 0).unwrap() else { panic!() };
    let draft = cert_event("kuma", &cert, &monitors, body.as_bytes(), 0);
    assert_eq!(draft.event.kind, "monitor.cert_expiring");
    assert_eq!(draft.event.subject, "kuma:monitor/12");
    assert_eq!(draft.event.title, "web-1 https's certificate expires in 7 days");
    assert_eq!(draft.event.data["days"], 7);
    assert_eq!(draft.event.data["monitor"]["id"], 12, "a number, as in a beat's");
    let unknown = cert_event("kuma", &cert, &[], body.as_bytes(), 0);
    assert_eq!(unknown.event.kind, "kuma.message");
    let mut twice = monitors.clone();
    twice.push(Monitor {
        id: 99,
        ..monitors[0].clone()
    });
    let ambiguous = cert_event("kuma", &cert, &twice, body.as_bytes(), 0);
    assert_eq!(ambiguous.event.kind, "kuma.message");
}

#[test]
fn a_beat_time_reads_as_utc() {
    assert_eq!(occurred("2026-12-11 10:00:00.123").unwrap(), "2026-12-11T10:00:00.123Z");
    assert_eq!(occurred("2026-12-11T10:00:00Z").unwrap(), "2026-12-11T10:00:00Z");
    for not in ["yesterday", "2026-12-11", "2026-12-11 10:00:00.", "2026-12-11 10:00:00+01:00"] {
        assert_eq!(occurred(not), None, "{not}");
    }
}

#[test]
fn metrics_give_each_monitors_status_and_labels() {
    let monitors = parse(METRICS);
    let ids: Vec<u64> = monitors.iter().map(|m| m.id).collect();
    assert_eq!(ids, [12, 13, 14]);
    assert_eq!(monitors[0].status, 1.0);
    assert_eq!(monitors[0].labels["env"], "prod");
    assert_eq!(monitors[1].labels["monitor_name"], "db \"primary\", eu");
    assert_eq!(monitors[1].labels["monitor_port"], "5432");
    assert_eq!(monitors[2].status, 2.0);
    assert!(parse("monitor_status{monitor_id=\"1\" 0\nmonitor_status{a=b} 1").is_empty());
}

#[test]
fn a_monitor_differs_when_down_unheard_or_up_after_down() {
    let monitors = parse(METRICS);
    let ids = |heard: &BTreeMap<String, Last>, settled: Millis| {
        let found = differing("kuma", &monitors, heard, settled);
        found.iter().map(|(m, k)| (m.id, *k)).collect::<Vec<_>>()
    };
    let mut heard = BTreeMap::new();
    let found = ids(&heard, 0);
    assert_eq!(found, [(13, "monitor.down")], "up and pending need no news");
    let down = |posted_at| Last { kind: "monitor.down".into(), posted_at };
    heard.insert("kuma:monitor/12".to_string(), down(Some(5)));
    heard.insert("kuma:monitor/13".to_string(), down(None));
    heard.insert("kuma:monitor/14".to_string(), down(None));
    let found = ids(&heard, 6);
    assert_eq!(found, [(12, "monitor.up")], "pending is never news");
    assert_eq!(ids(&heard, 5), [], "Kuma's gauge lags its hook until settled");
}

#[derive(Clone)]
struct FakeKuma(Arc<Mutex<(u16, String)>>);

impl FakeKuma {
    fn answer(&self, status: u16, text: &str) {
        *self.0.lock().unwrap() = (status, text.to_string());
    }
}

async fn metrics(State(kuma): State<FakeKuma>, headers: HeaderMap) -> (StatusCode, String) {
    let auth = headers.get("authorization").and_then(|v| v.to_str().ok());
    if auth != Some("Basic Om1rLTE=") {
        return (StatusCode::UNAUTHORIZED, String::new());
    }
    let (status, text) = kuma.0.lock().unwrap().clone();
    (StatusCode::from_u16(status).unwrap(), text)
}

struct Host {
    _dir: TempDir,
    hooks: Hooks,
    kuma: FakeKuma,
    clock: Arc<AtomicI64>,
}

impl Host {
    async fn new() -> Self {
        let fake = FakeKuma(Arc::new(Mutex::new((200, METRICS.to_string()))));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at: SocketAddr = listener.local_addr().unwrap();
        let app = axum::Router::new()
            .route("/metrics", get(metrics))
            .with_state(fake.clone());
        tokio::spawn(async move { axum::serve(listener, app).await });
        let dir = tempfile::tempdir().unwrap();
        let repo_dir = dir.path().join("repo");
        std::fs::create_dir_all(&repo_dir).unwrap();
        write_repo(&repo_dir);
        let connectors = format!(
            r#"{{ "kuma": {{ "type": "kuma", "url": "http://{at}/",
                    "token": {{ "secret": "kuma-hook" }},
                    "metrics_key": {{ "secret": "kuma-metrics" }} }} }}"#
        );
        std::fs::write(repo_dir.join("connectors.json"), connectors).unwrap();
        let secrets = dir.path().join("secrets");
        std::fs::create_dir_all(&secrets).unwrap();
        std::fs::write(secrets.join("kuma-hook"), "hook-1").unwrap();
        std::fs::write(secrets.join("kuma-metrics"), "mk-1\n").unwrap();
        let repo = Repo::load(&repo_dir).unwrap();
        let db = Db::open(&dir.path().join("host.db")).unwrap();
        let clock = Arc::new(AtomicI64::new(10 * DAY));
        let reading = clock.clone();
        let state = AppState::new(db, repo, Arc::new(move || reading.load(Ordering::SeqCst)));
        Host {
            _dir: dir,
            hooks: Hooks { state, secrets },
            kuma: fake,
            clock,
        }
    }

    fn kuma(&self) -> Kuma {
        let Connector::Kuma(kuma) = &self.hooks.state.repo().connectors["kuma"] else {
            panic!()
        };
        kuma.clone()
    }

    async fn reconcile(&self) {
        self.clock.fetch_add(1, Ordering::SeqCst);
        let kuma = self.kuma();
        reconcile(&self.hooks.state, &self.hooks.secrets, "kuma", &kuma).await;
    }

    async fn post(&self, body: &str) -> (u16, String) {
        let request = Request::builder()
            .method("POST")
            .uri("/hooks/kuma")
            .header("authorization", "Bearer hook-1")
            .body(Body::from(body.to_string()))
            .unwrap();
        let response = hooks::router(self.hooks.clone()).oneshot(request).await.unwrap();
        let status = response.status().as_u16();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
        (status, String::from_utf8_lossy(&bytes).into_owned())
    }

    async fn rows(&self, sql: &'static str) -> Vec<String> {
        self.hooks
            .state
            .db
            .read(move |conn| {
                let mut query = conn.prepare(sql)?;
                let rows = query.query_map([], |row| row.get::<_, String>(0))?;
                Ok(rows.map(Result::unwrap).collect())
            })
            .await
            .unwrap()
    }
}

/// Stored JSON, read as a value: a `--workspace` build turns on serde_json's
/// `preserve_order` (GPUI asks for it), so its text's key order differs by build.
fn json(text: &str) -> Value {
    serde_json::from_str(text).unwrap()
}

#[tokio::test]
async fn the_reconcile_reports_a_monitor_down_the_hook_never_told() {
    let host = Host::new().await;
    host.reconcile().await;
    let events = host.rows("SELECT kind || ' ' || subject FROM events").await;
    assert_eq!(events, ["monitor.down kuma:monitor/13"]);
    let data = json(&host.rows("SELECT data FROM events").await[0]);
    assert_eq!(data["synthetic"], true, "{data}");
    let monitor = &data["monitor"];
    assert_eq!(monitor["hostname"], "db-1", "a beat's shape: {data}");
    assert_eq!(monitor["id"], 13, "a number, as in a beat's: {data}");
    assert_eq!(monitor["port"], 5432, "{data}");
    let cases = host.rows("SELECT bot || ' ' || title FROM cases WHERE kind != 'host'").await;
    assert_eq!(cases, ["sentinel db \"primary\", eu is down"]);
    let reconciled = host.rows("SELECT data FROM log WHERE type = 'connector.reconciled'").await;
    let reconciled: Vec<Value> = reconciled.iter().map(|data| json(data)).collect();
    let expected = serde_json::json!({ "connector": "kuma", "reported": ["kuma:monitor/13"] });
    assert_eq!(reconciled, [expected]);
    assert!(host.hooks.state.connectors.of("kuma").reconciled_at.is_some());
    host.reconcile().await;
    assert_eq!(host.rows("SELECT CAST(id AS TEXT) FROM events").await.len(), 1, "no news twice");
    host.kuma.answer(200, &METRICS.replace("\"5432\"} 0", "\"5432\"} 1"));
    host.reconcile().await;
    let kinds = host.rows("SELECT kind FROM events ORDER BY id").await;
    assert_eq!(kinds, ["monitor.down", "monitor.up"]);
}

#[tokio::test]
async fn a_monitor_the_connector_does_not_pick_is_never_news() {
    let host = Host::new().await;
    let picks = |monitors: &'static str| {
        let repo = host.hooks.state.repo();
        let mut repo = Repo::clone(&repo);
        let Some(Connector::Kuma(kuma)) = repo.connectors.get_mut("kuma") else { panic!() };
        kuma.monitors = serde_json::from_str(monitors).unwrap();
        host.hooks.state.accept(repo);
    };
    picks(r#"["web-1 https"]"#);
    host.reconcile().await;
    let events = "SELECT kind || ' ' || subject FROM events ORDER BY id";
    assert!(host.rows(events).await.is_empty(), "13 is down, and not picked");
    assert!(host.hooks.state.connectors.of("kuma").problems.is_empty());
    assert_eq!(host.post(BEAT_DOWN).await.0, 200);
    assert_eq!(host.rows(events).await, ["monitor.down kuma:monitor/12"]);

    picks("[13]");
    let later = BEAT_DOWN.replace("10:00:00.123", "11:00:00.123");
    let (status, answer) = host.post(&later).await;
    assert_eq!(status, 202, "{answer}");
    assert_eq!(json(&answer), serde_json::json!({ "stored": false, "followed": false }));
    let cert = serde_json::json!({ "heartbeat": null, "monitor": null, "msg": CERT }).to_string();
    assert_eq!(host.post(&cert).await.0, 202, "its certificate is no news either");
    let ignored = host.rows("SELECT data FROM log WHERE type = 'hook.ignored'").await;
    let kinds: Vec<Value> = ignored.iter().map(|data| json(data)["event"].clone()).collect();
    assert_eq!(kinds, ["monitor.down", "monitor.cert_expiring"]);
    let test = r#"{ "heartbeat": null, "monitor": null, "msg": "Sentinel Testing" }"#;
    assert_eq!(host.post(test).await.0, 200, "a message about no monitor is kept");
    host.reconcile().await;
    let subjects = host.rows("SELECT subject FROM events ORDER BY id").await;
    assert_eq!(subjects, ["kuma:monitor/12", "kuma:message", "kuma:monitor/13"]);

    picks(r#"[13, "wbe-1 https"]"#);
    host.reconcile().await;
    host.reconcile().await;
    let problems = host.hooks.state.connectors.of("kuma").problems;
    let why = &problems[&Part::Monitors];
    assert!(why.contains("no active monitor \"wbe-1 https\","), "{why}");
    let failing = host.rows("SELECT data FROM log WHERE type = 'connector.failing'").await;
    assert_eq!(failing.len(), 1, "said once: {failing:?}");
    picks("[13, 12]");
    assert!(host.hooks.state.connectors.of("kuma").problems.is_empty(), "of another choice");

    host.kuma.answer(200, &METRICS.replace("\"5432\"} 0", "\"5432\"} 1"));
    let before = host.kuma();
    picks("[12]");
    reconcile(&host.hooks.state, &host.hooks.secrets, "kuma", &before).await;
    let last = host.rows("SELECT kind FROM events WHERE subject = 'kuma:monitor/13'").await;
    assert_eq!(last, ["monitor.down"], "a round begun before the choice keeps to it");
}

#[tokio::test]
async fn a_hook_heard_while_the_metrics_were_read_wins_over_them() {
    let host = Host::new().await;
    let (heard, newest) = host.hooks.state.db.read(|conn| heard(conn, "kuma")).await.unwrap();
    let posted = BEAT_DOWN
        .replace("\"id\": 12", "\"id\": 13")
        .replace("\"monitorID\": 12", "\"monitorID\": 13")
        .replace("\"status\": 0", "\"status\": 1");
    assert_eq!(host.post(&posted).await.0, 200);
    let monitors = parse(METRICS);
    let repo = host.hooks.state.repo();
    let reported = host
        .hooks
        .state
        .db
        .write(move |tx| {
            let differing = differing("kuma", &monitors, &heard, 0);
            report(tx, &repo, "kuma", &differing, newest, 1)
        })
        .await
        .unwrap();
    assert!(reported.is_empty(), "{reported:?}");
    let kinds = host.rows("SELECT kind FROM events").await;
    assert_eq!(kinds, ["monitor.up"]);
}

#[tokio::test]
async fn kumas_hook_wins_over_metrics_that_do_not_show_it_yet_until_it_settles() {
    let host = Host::new().await;
    assert_eq!(host.post(BEAT_DOWN).await.0, 200);
    host.reconcile().await;
    let twelve = "SELECT kind FROM events WHERE subject = 'kuma:monitor/12' ORDER BY id";
    assert_eq!(host.rows(twelve).await, ["monitor.down"], "Kuma's gauge lags its hook");
    host.clock.fetch_add(SETTLE, Ordering::SeqCst);
    host.reconcile().await;
    assert_eq!(host.rows(twelve).await, ["monitor.down", "monitor.up"]);
    let data = "SELECT data FROM events WHERE subject = 'kuma:monitor/12' ORDER BY id DESC";
    let data = json(&host.rows(data).await[0]);
    let monitor = &data["monitor"];
    assert!(monitor["hostname"].is_null(), "Kuma's \"null\" is null: {data}");
    assert_eq!(monitor["id"], 12, "{data}");
    assert!(monitor["port"].is_null(), "{data}");
}

#[tokio::test]
async fn a_kuma_that_cannot_be_read_is_failing_once_until_it_can() {
    let host = Host::new().await;
    host.kuma.answer(404, "");
    host.reconcile().await;
    host.reconcile().await;
    let failing = host.rows("SELECT data FROM log WHERE type = 'connector.failing'").await;
    assert_eq!(failing.len(), 1, "{failing:?}");
    assert!(failing[0].contains("Prometheus endpoint is off"), "{failing:?}");
    assert!(failing[0].contains("\"part\":\"reconcile\""), "{failing:?}");
    std::fs::write(host.hooks.secrets.join("kuma-metrics"), "mk-2").unwrap();
    host.kuma.answer(200, METRICS);
    host.reconcile().await;
    let failing = host.rows("SELECT data FROM log WHERE type = 'connector.failing'").await;
    assert!(failing[1].contains("refuses the metrics key"), "{failing:?}");
    std::fs::write(host.hooks.secrets.join("kuma-metrics"), "mk-1").unwrap();
    host.kuma.answer(200, "monitor_status{monitor_name=\"web\",monitor_type=\"http\"} 1\n");
    host.reconcile().await;
    let failing = host.rows("SELECT data FROM log WHERE type = 'connector.failing'").await;
    assert!(failing[2].contains("Uptime Kuma 2 or later"), "{failing:?}");
    host.kuma.answer(200, "# no monitors yet\n");
    host.reconcile().await;
    assert_eq!(host.rows("SELECT data FROM log WHERE type = 'connector.ok'").await.len(), 1);
    assert!(host.hooks.state.connectors.of("kuma").problems.is_empty());
}

#[tokio::test]
async fn a_metrics_answer_past_its_size_is_failing_and_read_no_further() {
    let host = Host::new().await;
    let line = "monitor_status{monitor_id=\"1\"} 0\n";
    host.kuma.answer(200, &line.repeat(METRICS_MAX / line.len() + 1));
    host.reconcile().await;
    let failing = host.rows("SELECT data FROM log WHERE type = 'connector.failing'").await;
    assert!(failing[0].contains("with more than 4 MiB"), "{failing:?}");
    assert!(host.rows("SELECT CAST(id AS TEXT) FROM events").await.is_empty());
}

#[tokio::test]
async fn a_round_reports_at_most_its_share_and_the_rest_the_next() {
    let host = Host::new().await;
    let down = (1..=REPORT_MAX + 10)
        .map(|id| format!("monitor_status{{monitor_name=\"m{id}\",monitor_id=\"{id}\"}} 0\n"))
        .collect::<String>();
    host.kuma.answer(200, &down);
    host.reconcile().await;
    assert_eq!(host.rows("SELECT CAST(id AS TEXT) FROM events").await.len(), REPORT_MAX);
    let reconciled = host.rows("SELECT data FROM log WHERE type = 'connector.reconciled'").await;
    assert_eq!(json(&reconciled[0])["held"], 10, "{reconciled:?}");
    host.reconcile().await;
    assert_eq!(host.rows("SELECT CAST(id AS TEXT) FROM events").await.len(), REPORT_MAX + 10);
    let reconciled = host.rows("SELECT data FROM log WHERE type = 'connector.reconciled'").await;
    assert!(json(&reconciled[1]).get("held").is_none(), "{reconciled:?}");
}

#[test]
fn a_monitor_id_past_eighteen_digits_is_no_monitor() {
    let text = "monitor_status{monitor_id=\"1234567890123456789\"} 0\n\
                monitor_status{monitor_id=\"123456789012345678\"} 0\n";
    let ids: Vec<u64> = parse(text).into_iter().map(|m| m.id).collect();
    assert_eq!(ids, [123456789012345678]);
}

#[tokio::test]
async fn kumas_hook_opens_the_monitors_case_and_a_repeat_joins_it() {
    let host = Host::new().await;
    let (status, answer) = host.post(BEAT_DOWN).await;
    assert_eq!((status, answer.as_str()), (200, r#"{"stored":true}"#));
    let (_, again) = host.post(BEAT_DOWN).await;
    assert_eq!(again, r#"{"stored":false}"#);
    let resent = BEAT_DOWN.replace("10:00:00.123", "10:10:00.000");
    assert_eq!(host.post(&resent).await.1, r#"{"stored":true}"#);
    let cases = host.rows("SELECT title FROM cases WHERE kind != 'host'").await;
    assert_eq!(cases, ["web-1 https is down"]);
    let on_case = host.rows("SELECT CAST(COUNT(*) AS TEXT) FROM case_events").await;
    assert_eq!(on_case, ["2"]);
    let unauthorized = Request::builder()
        .method("POST")
        .uri("/hooks/kuma")
        .body(Body::from(BEAT_DOWN))
        .unwrap();
    let response = hooks::router(host.hooks.clone()).oneshot(unauthorized).await.unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn kumas_certificate_warning_lands_on_its_monitor() {
    let host = Host::new().await;
    let body = format!(r#"{{ "heartbeat": null, "monitor": null, "msg": "{CERT}" }}"#);
    assert_eq!(host.post(&body).await.0, 200);
    let test = r#"{ "heartbeat": null, "monitor": null, "msg": "Ops Kuma Testing" }"#;
    assert_eq!(host.post(test).await.0, 200);
    let events = host.rows("SELECT kind || ' ' || subject FROM events ORDER BY id").await;
    assert_eq!(events, ["monitor.cert_expiring kuma:monitor/12", "kuma.message kuma:message"]);
    host.kuma.answer(404, "");
    let other = body.replace("7 days", "6 days");
    assert_eq!(host.post(&other).await.0, 200);
    let last = host.rows("SELECT kind FROM events ORDER BY id DESC LIMIT 1").await;
    assert_eq!(last, ["kuma.message"], "without /metrics the warning stays a message");
}

#[tokio::test]
async fn a_verify_reads_its_monitor_from_metrics_and_a_failed_read_is_no_reading_of_up() {
    let host = Host::new().await;
    let state = host.hooks.state.clone();
    let verifies: Vec<i64> = state
        .db
        .write(|tx| {
            let mut made = Vec::new();
            for monitor in ["12", "13", "99"] {
                let (case, _) = crate::tools::tests::case_and_wake(tx);
                tx.execute(
                    "UPDATE case_subjects SET subject = ?2 WHERE case_id = ?1",
                    rusqlite::params![case, format!("kuma:monitor/{monitor}")],
                )?;
                let body = json!({ "action": "docker.restart", "argv": ["docker"],
                                   "commits": {} });
                let run = crate::runs::queue(
                    tx, case, "sentinel", None, None, &body, "ssh-exec", false, 1,
                )?;
                let spec = crate::actions::Verify {
                    probe: "kuma.monitor.status".into(),
                    of: "case.subject".into(),
                    first_after: 0,
                    then: 1,
                    every: 1,
                };
                made.push(crate::verify::schedule(tx, run, &spec, 1)?.unwrap());
            }
            Ok(made)
        })
        .await
        .unwrap();
    let now = state.now();
    let due = state.db.read(move |conn| crate::verify::due(conn, now)).await.unwrap();
    assert_eq!(due.len(), 3);
    crate::verify::read_round(&state, &host.hooks.secrets, due).await;
    let readings = |state: AppState| async move {
        state
            .db
            .read(|conn| {
                let mut stmt = conn.prepare("SELECT status, taken FROM verifies ORDER BY id")?;
                let rows = stmt.query_map([], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })?;
                Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
            })
            .await
            .unwrap()
    };
    let first = readings(state.clone()).await;
    assert_eq!(first[0].0, "waiting", "12 is up: one more reading to come");
    assert!(first[0].1.contains(r#""status":"up""#), "{}", first[0].1);
    assert_eq!(first[1].0, "failed", "13 is down");
    assert!(first[2].1.contains(r#""status":"missing""#), "{}", first[2].1);

    host.kuma.answer(500, "");
    host.clock.fetch_add(10, Ordering::SeqCst);
    let now = state.now();
    let due = state.db.read(move |conn| crate::verify::due(conn, now)).await.unwrap();
    crate::verify::read_round(&state, &host.hooks.secrets, due).await;
    let second = readings(state.clone()).await;
    assert_eq!(second[0].0, "unverified", "a read that failed is not a reading of up");
    assert!(second[0].1.contains("answers 500"), "{}", second[0].1);
    assert_eq!(verifies.len(), 3);
}
