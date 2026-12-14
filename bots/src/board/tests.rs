use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use axum::extract::{Path as Segment, RawQuery, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use serde_json::{Value, json};
use tempfile::TempDir;

use super::*;
use crate::config::Repo;
use crate::config::tests::write_repo;
use crate::db::Db;

/// GitHub and Gitea as the host calls them, GitHub under `/gh`, Gitea under `/gt`.
#[derive(Clone, Default)]
struct Fake(Arc<Mutex<Served>>);

#[derive(Default)]
struct Served {
    /// Each repository's privacy, by `owner/repo`: `private`, `internal` or `public`.
    repos: BTreeMap<String, &'static str>,
    /// The issues held, in the order made.
    issues: Vec<Value>,
    /// The board's Status options on GitHub, or its columns on Gitea.
    columns: Vec<&'static str>,
    /// What it answers a new issue with instead, after it made the issue; 0 drops the
    /// connection without an answer.
    open_status: Option<u16>,
    /// Each call heard: its method and path.
    heard: Vec<String>,
    /// The GraphQL variables of each mutation.
    mutations: Vec<Value>,
    /// Each issue id put in a column on Gitea, with the column.
    placed: Vec<(u64, u64)>,
    /// Owners that are organisations on Gitea.
    orgs: Vec<&'static str>,
    /// The issues added to the GitHub board, by node id.
    added: Vec<String>,
    /// Whether the issue list shows nothing, as when the issue is past the newest 50.
    hide_issues: bool,
    /// Whether the issue list answers 500.
    fail_lists: bool,
}

impl Fake {
    fn with<T>(&self, f: impl FnOnce(&mut Served) -> T) -> T {
        f(&mut self.0.lock().unwrap())
    }

    fn hear(&self, call: String, headers: &HeaderMap) -> bool {
        let auth = headers.get("authorization").and_then(|v| v.to_str().ok());
        let fine = matches!(auth, Some("Bearer gh-token-1" | "token gt-token-1"));
        self.with(|s| s.heard.push(call));
        fine
    }
}

fn json_of(status: u16, value: Value) -> Response {
    (StatusCode::from_u16(status).unwrap(), axum::Json(value)).into_response()
}

async fn user(State(fake): State<Fake>, headers: HeaderMap) -> Response {
    if !fake.hear("GET user".into(), &headers) {
        return json_of(401, json!({ "message": "Bad credentials" }));
    }
    json_of(200, json!({ "login": "deskbot" }))
}

async fn repository(
    State(fake): State<Fake>,
    Segment((owner, repo)): Segment<(String, String)>,
    headers: HeaderMap,
) -> Response {
    fake.hear(format!("GET repos/{owner}/{repo}"), &headers);
    match fake.with(|s| s.repos.get(&format!("{owner}/{repo}")).copied()) {
        None => json_of(404, json!({ "message": "Not Found" })),
        Some(kind) => json_of(
            200,
            json!({ "private": kind != "public", "internal": kind == "internal",
                    "visibility": kind }),
        ),
    }
}

async fn issues(
    State(fake): State<Fake>,
    Segment((owner, repo)): Segment<(String, String)>,
    query: RawQuery,
    headers: HeaderMap,
) -> Response {
    let query = query.0.unwrap_or_default();
    fake.hear(format!("GET repos/{owner}/{repo}/issues?{query}"), &headers);
    let creator = query.contains("creator=deskbot") || query.contains("created_by=deskbot");
    if fake.with(|s| s.fail_lists) {
        return json_of(500, json!({ "message": "the list broke" }));
    }
    let held = fake.with(|s| if s.hide_issues { Vec::new() } else { s.issues.clone() });
    let mut listed: Vec<Value> = held.into_iter().filter(|_| creator).collect();
    listed.reverse();
    json_of(200, json!(listed))
}

async fn open(
    State(fake): State<Fake>,
    Segment((owner, repo)): Segment<(String, String)>,
    headers: HeaderMap,
    body: axum::Json<Value>,
) -> Response {
    fake.hear(format!("POST repos/{owner}/{repo}/issues"), &headers);
    let (issue, status) = fake.with(|s| {
        let number = s.issues.len() as u64 + 11;
        let issue = json!({ "number": number, "id": 900 + number,
                            "node_id": format!("I_{number}"),
                            "html_url": format!("https://git.test/{owner}/{repo}/issues/{number}"),
                            "title": body["title"], "body": body["body"] });
        s.issues.push(issue.clone());
        (issue, s.open_status.unwrap_or(201))
    });
    if status == 0 {
        // Unwinding out of the handler makes the server drop the connection unanswered.
        std::panic::resume_unwind(Box::new("the connection drops"));
    }
    json_of(status, issue)
}

async fn graphql(
    State(fake): State<Fake>,
    headers: HeaderMap,
    body: axum::Json<Value>,
) -> Response {
    let query = body["query"].as_str().unwrap_or_default().to_string();
    fake.hear("POST graphql".into(), &headers);
    let variables = body["variables"].clone();
    if query.contains("projectV2(number") {
        let names = fake.with(|s| s.columns.clone());
        let options: Vec<Value> = names
            .iter()
            .enumerate()
            .map(|(i, name)| json!({ "id": format!("opt{i}"), "name": name }))
            .collect();
        let project = json!({ "id": "PVT_1", "field": { "id": "PVTSSF_1", "options": options } });
        return json_of(200, json!({ "data": { "owner": { "projectV2": project } } }));
    }
    if query.contains("projectItems") {
        let id = variables["issue"].as_str().unwrap_or_default().to_string();
        let on = fake.with(|s| s.added.contains(&id));
        let nodes = if on { json!([{ "project": { "id": "PVT_1" } }]) } else { json!([]) };
        let node = json!({ "node": { "projectItems": { "nodes": nodes } } });
        return json_of(200, json!({ "data": node }));
    }
    fake.with(|s| s.mutations.push(variables.clone()));
    if query.contains("addProjectV2ItemById") {
        let content = variables["content"].as_str().unwrap_or_default().to_string();
        fake.with(|s| s.added.push(content));
        let item = format!("PVTI_{}", variables["content"].as_str().unwrap_or_default());
        let added = json!({ "addProjectV2ItemById": { "item": { "id": item } } });
        return json_of(200, json!({ "data": added }));
    }
    let set = json!({ "updateProjectV2ItemFieldValue": { "clientMutationId": null } });
    json_of(200, json!({ "data": set }))
}

async fn org(
    State(fake): State<Fake>,
    Segment(owner): Segment<String>,
    headers: HeaderMap,
) -> Response {
    fake.hear(format!("GET orgs/{owner}"), &headers);
    if fake.with(|s| s.orgs.contains(&owner.as_str())) {
        json_of(200, json!({ "username": owner }))
    } else {
        json_of(404, json!({ "message": "org does not exist" }))
    }
}

async fn columns(
    State(fake): State<Fake>,
    Segment((owner, id)): Segment<(String, u64)>,
    headers: HeaderMap,
) -> Response {
    fake.hear(format!("GET orgs/{owner}/projects/{id}/columns"), &headers);
    let names = fake.with(|s| s.columns.clone());
    let columns: Vec<Value> = names
        .iter()
        .enumerate()
        .map(|(i, title)| json!({ "id": 70 + i, "title": title }))
        .collect();
    json_of(200, json!(columns))
}

async fn timeline(
    State(fake): State<Fake>,
    Segment((owner, repo, number)): Segment<(String, String, u64)>,
    headers: HeaderMap,
) -> Response {
    fake.hear(format!("GET repos/{owner}/{repo}/issues/{number}/timeline"), &headers);
    let on = fake.with(|s| s.placed.iter().any(|(issue, _)| *issue == 900 + number));
    let events = if on { json!([{ "type": "project", "project_id": 1 }]) } else { json!([]) };
    json_of(200, events)
}

async fn place(
    State(fake): State<Fake>,
    Segment((owner, id, column, issue)): Segment<(String, u64, u64, u64)>,
    headers: HeaderMap,
) -> Response {
    let call = format!("POST orgs/{owner}/projects/{id}/columns/{column}/issues/{issue}");
    fake.hear(call, &headers);
    fake.with(|s| s.placed.push((issue, column)));
    StatusCode::NO_CONTENT.into_response()
}

struct Host {
    _dir: TempDir,
    state: AppState,
    secrets: PathBuf,
    fake: Fake,
}

impl Host {
    /// A host whose `connectors.json` is `connectors`, with `secrets` in its store.
    async fn with(fake: Fake, connectors: &Value, secrets: &[(&str, &str)]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let repo_dir = dir.path().join("repo");
        std::fs::create_dir_all(&repo_dir).unwrap();
        write_repo(&repo_dir);
        std::fs::write(repo_dir.join("connectors.json"), connectors.to_string()).unwrap();
        let bot = repo_dir.join("bots/sentinel/bot.json");
        let listed = std::fs::read_to_string(&bot)
            .unwrap()
            .replace(r#""actions": []"#, r#""actions": ["board.file"]"#);
        std::fs::write(&bot, listed).unwrap();
        let store = dir.path().join("secrets");
        std::fs::create_dir_all(&store).unwrap();
        for (name, value) in secrets {
            std::fs::write(store.join(name), value).unwrap();
        }
        let repo = Repo::load(&repo_dir).unwrap();
        let db = Db::open(&dir.path().join("host.db")).unwrap();
        let state = AppState::new(db, repo, Arc::new(|| 1_000));
        state
            .db
            .write(|tx| {
                tx.execute(
                    "INSERT INTO cases (id, bot, kind, title, status, priority, opened_at,
                                        updated_at, tainted)
                     VALUES (1, 'sentinel', 'support', 'the portal', 'open', 'normal', 0, 0, 1)",
                    [],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        Host { _dir: dir, state, secrets: store, fake }
    }

    async fn new() -> Self {
        let fake = Fake::default();
        fake.with(|s| {
            s.repos.insert("acme/portal".into(), "private");
            s.repos.insert("acme/site".into(), "public");
            s.repos.insert("acme/intranet".into(), "internal");
            s.columns = vec!["📋 Backlog", "Ready", "In progress", "Done"];
            s.orgs = vec!["acme"];
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at: SocketAddr = listener.local_addr().unwrap();
        let column = "/gt/api/v1/orgs/{owner}/projects/{id}/columns/{column}/issues/{issue}";
        let app = axum::Router::new()
            .route("/gh/user", get(user))
            .route("/gh/repos/{owner}/{repo}", get(repository))
            .route("/gh/repos/{owner}/{repo}/issues", get(issues).post(open))
            .route("/gh/graphql", post(graphql))
            .route("/gt/api/v1/user", get(user))
            .route("/gt/api/v1/repos/{owner}/{repo}", get(repository))
            .route("/gt/api/v1/repos/{owner}/{repo}/issues", get(issues).post(open))
            .route("/gt/api/v1/orgs/{owner}", get(org))
            .route("/gt/api/v1/repos/{owner}/{repo}/issues/{number}/timeline", get(timeline))
            .route("/gt/api/v1/orgs/{owner}/projects/{id}/columns", get(columns))
            .route(column, post(place))
            .with_state(fake.clone());
        tokio::spawn(async move { axum::serve(listener, app).await });
        let github = "https://github.com/orgs/acme/projects/1";
        let connectors = json!({ "board": { "type": "board",
            "hosts": {
                "github": { "kind": "github", "url": format!("http://{at}/gh"),
                            "token": { "secret": "board-github" } },
                "git": { "kind": "gitea", "url": format!("http://{at}/gt"),
                         "token": { "secret": "board-gitea" } } },
            "repos": {
                "github/acme/portal": { "board": github },
                "github/acme/site": { "board": github },
                "github/acme/intranet": { "board": github },
                "git/acme/portal": { "board": format!("http://{at}/gt/acme/-/projects/1") },
                "git/ann/notes": { "board": format!("http://{at}/gt/ann/-/projects/2") } } } });
        let secrets = [("board-github", "gh-token-1\n"), ("board-gitea", "gt-token-1\n")];
        Host::with(fake, &connectors, &secrets).await
    }

    /// Queues a `board.file` run on case 1 for `repo`, as `act` does.
    async fn queued(&self, repo: &str) -> Started {
        let input = json!({ "repo": repo, "title": "Invoice PDF shows last year's VAT",
                            "text": "Ann's invoice 2026-118 shows 19% VAT.\nSee the case." });
        let body = json!({ "action": BOARD_FILE, "input": input });
        let kept = body.clone();
        let id = self
            .state
            .db
            .write(move |tx| {
                crate::runs::queue(tx, 1, "sentinel", None, None, &kept, "board", true, 0)
            })
            .await
            .unwrap();
        Started { id, case: 1, body, runner: "board".into(), kind: "action".into() }
    }

    async fn run(&self, started: Started) -> Ran {
        let hands = BoardHands { state: self.state.clone(), secrets: self.secrets.clone() };
        hands.run(started).await
    }

    async fn host_id(&self) -> String {
        self.state.db.write(|tx| crate::devices::host_id(tx)).await.unwrap()
    }

    fn heard(&self, what: &str) -> usize {
        self.fake.with(|s| s.heard.iter().filter(|h| h.starts_with(what)).count())
    }

    async fn filed(&self) -> Vec<(String, i64, Option<String>, Option<String>)> {
        self.state
            .db
            .read(|conn| {
                let mut rows = conn.prepare(
                    "SELECT repo, number, column_name, place_error FROM filed ORDER BY id",
                )?;
                let rows =
                    rows.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
                Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
            })
            .await
            .unwrap()
    }

    async fn held(&self) -> Vec<String> {
        self.state
            .db
            .read(|conn| {
                let mut rows = conn.prepare(
                    "SELECT subject FROM case_subjects WHERE case_id = 1 AND until IS NULL",
                )?;
                let rows = rows.query_map([], |r| r.get(0))?;
                Ok(rows.collect::<rusqlite::Result<Vec<String>>>()?)
            })
            .await
            .unwrap()
    }
}

#[tokio::test]
async fn a_case_files_an_issue_in_a_private_repository_and_puts_it_in_todo() {
    let host = Host::new().await;
    let started = host.queued("github/acme/portal").await;
    let run = started.id;
    let ran = host.run(started).await;
    assert_eq!(ran.exit_code, Some(0), "{ran:?}");
    let output = &ran.output;
    assert!(output.starts_with("Filed github/acme/portal#11: \"Invoice PDF"), "{output}");
    assert!(output.contains("on the board in 📋 Backlog; moving it on is the owner's"));
    let issue = host.fake.with(|s| s.issues[0].clone());
    let body = issue["body"].as_str().unwrap();
    assert!(body.starts_with("Ann's invoice 2026-118 shows 19% VAT.\nSee the case.\n\n---\n"));
    assert!(body.contains("Filed by the bot sentinel from case c_1"), "{body}");
    let host_id = host.host_id().await;
    assert!(body.ends_with(&format!("{}\n", marker(&host_id, 1, run))), "{body}");
    let mutations = host.fake.with(|s| s.mutations.clone());
    assert_eq!(mutations[0], json!({ "project": "PVT_1", "content": "I_11" }));
    assert_eq!(mutations[1]["item"], "PVTI_I_11");
    assert_eq!(mutations[1]["option"], "opt0", "the Backlog option, Todo's role");
    let filed = ("github/acme/portal".to_string(), 11, Some("📋 Backlog".to_string()), None);
    assert_eq!(host.filed().await, [filed]);
    assert!(host.held().await.contains(&"board:github/acme/portal#11".to_string()));
    let handoff = host
        .state
        .db
        .read(|conn| {
            let sql = "SELECT data FROM timeline WHERE kind = 'handoff'";
            Ok(conn.query_row(sql, [], |r| r.get::<_, String>(0))?)
        })
        .await
        .unwrap();
    assert!(handoff.contains("\"issue\":\"github/acme/portal#11\""), "{handoff}");
}

#[tokio::test]
async fn a_public_or_internal_repository_gets_nothing() {
    let host = Host::new().await;
    let repos = [
        ("github/acme/site", "acme/site is public"),
        ("github/acme/intranet", "acme/intranet is internal"),
    ];
    for (repo, why) in repos {
        let ran = host.run(host.queued(repo).await).await;
        let error = ran.error.unwrap_or_default();
        assert!(error.starts_with(why), "{error}");
        assert!(error.ends_with("nothing was filed"), "{error}");
    }
    assert_eq!(host.heard("POST repos"), 0);
    assert!(host.filed().await.is_empty());
}

#[tokio::test]
async fn a_lost_answer_is_settled_at_once_by_looking_for_the_issue() {
    let host = Host::new().await;
    // The issue was made, and the answer saying so was lost: a failed run is not run again,
    // and the bot's next try is a run of its own, so the run settles it now.
    host.fake.with(|s| s.open_status = Some(502));
    let ran = host.run(host.queued("github/acme/portal").await).await;
    assert_eq!(ran.exit_code, Some(0), "{ran:?}");
    assert!(ran.output.starts_with("Filed github/acme/portal#11"), "{}", ran.output);
    assert_eq!(host.filed().await.len(), 1);
    // When the host cannot look, nobody knows: the owner is asked.
    host.fake.with(|s| {
        s.open_status = Some(0);
        s.fail_lists = false;
    });
    let started = host.queued("github/acme/portal").await;
    let hide = host.fake.clone();
    tokio::spawn(async move {
        // The list breaks once the issue went out.
        while hide.with(|s| s.issues.len()) < 2 {
            tokio::task::yield_now().await;
        }
        hide.with(|s| s.fail_lists = true);
    });
    let unknown = host.run(started.clone()).await;
    assert!(unknown.uncertain, "{unknown:?}");
    let error = unknown.error.unwrap_or_default();
    assert!(error.contains("whether the issue was filed is unknown"), "{error}");
    // Retried after a restart, the run finds the issue it filed.
    host.fake.with(|s| {
        s.open_status = None;
        s.fail_lists = false;
    });
    let again = host.run(started).await;
    let output = &again.output;
    assert!(output.starts_with("github/acme/portal#12 was filed already"), "{output}");
    assert_eq!(host.heard("POST repos"), 2, "no third issue");
}

#[tokio::test]
async fn an_unknown_filing_asks_the_owner_where_to_look() {
    let host = Host::new().await;
    let started = host.queued("github/acme/portal").await;
    let run = started.id;
    let question: String = host
        .state
        .db
        .write(move |tx| {
            crate::runs::take(tx, None, 2)?.unwrap();
            let lost = Ran {
                error: Some("git.test answers 502, after the request went out".into()),
                uncertain: true,
                ..Ran::default()
            };
            crate::runs::finish(tx, run, &lost, 3)?;
            let purpose = crate::cases::HostPurpose::UnknownOutcome { run: Some(run) };
            let ask = crate::cases::open_host_ask(tx, 1, purpose)?.unwrap();
            Ok(tx.query_row("SELECT question FROM asks WHERE id = ?1", [ask], |r| r.get(0))?)
        })
        .await
        .unwrap();
    let wanted = format!(
        "Whether r_{run} filed the issue \"Invoice PDF shows last year's VAT\" in \
         github/acme/portal is unknown: git.test answers 502, after the request went out. Look \
         among that repository's issues for one whose text ends with \"{}\". The host does not \
         file it again by itself. Was it filed?",
        marker(&host.host_id().await, 1, run)
    );
    assert_eq!(question, wanted);
}

#[tokio::test]
async fn a_run_that_kept_its_issue_files_no_second_one_whatever_the_list_shows() {
    let host = Host::new().await;
    let started = host.queued("github/acme/portal").await;
    host.run(started.clone()).await;
    // The issue is past the 50 newest, and the host stopped before it finished the run.
    host.fake.with(|s| s.hide_issues = true);
    let again = host.run(started).await;
    assert!(again.output.contains("was filed already"), "{}", again.output);
    assert_eq!(host.heard("POST repos"), 1);
}

#[tokio::test]
async fn a_run_retried_after_its_issue_went_on_the_board_leaves_it_where_it_is() {
    let host = Host::new().await;
    for repo in ["github/acme/portal", "git/acme/portal"] {
        let started = host.queued(repo).await;
        host.run(started.clone()).await;
        // The host stopped after the board took the issue and before it noted so; the owner
        // may have moved it since.
        host.state
            .db
            .write(|tx| {
                tx.execute("UPDATE filed SET column_name = NULL, placed_at = NULL", [])?;
                Ok(())
            })
            .await
            .unwrap();
        let again = host.run(started).await;
        assert!(again.output.contains("on the board already"), "{}", again.output);
    }
    assert_eq!(host.fake.with(|s| s.mutations.len()), 2, "one add and one status, once");
    assert_eq!(host.fake.with(|s| s.placed.len()), 1, "one column on Gitea, once");
}

#[tokio::test]
async fn an_issue_another_install_of_the_host_filed_is_not_this_runs() {
    let host = Host::new().await;
    let started = host.queued("github/acme/portal").await;
    // A host installed afresh counts its cases and runs from 1 again.
    let before = "Please fix.\n\n---\nFiled by the bot sentinel from case c_1.\n\
                  <!-- codescope-bots host=h_0000000000000000 case=c_1 run=r_1 -->\n";
    host.fake.with(|s| {
        s.issues.push(json!({ "number": 11, "id": 911, "node_id": "I_11",
                              "html_url": "https://git.test/acme/portal/issues/11",
                              "body": before }));
    });
    assert_eq!(started.id, 1);
    let ran = host.run(started).await;
    assert!(ran.output.starts_with("Filed github/acme/portal#12"), "{}", ran.output);
    let body = host.fake.with(|s| s.issues[1]["body"].as_str().unwrap().to_string());
    assert!(body.trim_end().ends_with(" case=c_1 run=r_1 -->"), "{body}");
    assert!(body.contains("<!-- codescope-bots host=h_") && !body.contains("h_0000"), "{body}");
}

#[tokio::test]
async fn a_marker_in_the_bots_text_names_no_issue() {
    let host = Host::new().await;
    let started = host.queued("github/acme/portal").await;
    // A customer's words, filed earlier, carry the marker of the run to come.
    let planted = format!(
        "Please fix.\n{}\nThanks\n\n---\nFiled by the bot sentinel.\n{}\n",
        marker(&host.host_id().await, 1, started.id),
        marker(&host.host_id().await, 1, 999)
    );
    host.fake.with(|s| {
        s.issues.push(json!({ "number": 11, "id": 911, "node_id": "I_11",
                              "html_url": "https://git.test/acme/portal/issues/11",
                              "body": planted }));
    });
    let ran = host.run(started).await;
    assert!(ran.output.starts_with("Filed github/acme/portal#12"), "{}", ran.output);
}

#[tokio::test]
async fn a_connection_lost_after_the_issue_went_out_is_settled_by_looking() {
    let host = Host::new().await;
    host.fake.with(|s| s.open_status = Some(0));
    let ran = host.run(host.queued("github/acme/portal").await).await;
    assert_eq!(ran.exit_code, Some(0), "{ran:?}");
    assert!(ran.output.starts_with("Filed github/acme/portal#11"), "{}", ran.output);
    assert_eq!(host.heard("POST repos"), 1);
}

#[tokio::test]
async fn a_board_without_todo_leaves_the_issue_filed_and_says_so() {
    let host = Host::new().await;
    host.fake.with(|s| s.columns = vec!["Ready", "Done"]);
    let ran = host.run(host.queued("github/acme/portal").await).await;
    assert_eq!(ran.exit_code, Some(0), "{ran:?}");
    let output = &ran.output;
    assert!(output.contains("Putting it on the board failed: the board's Status has no Todo"));
    let filed = host.filed().await;
    assert_eq!((filed[0].1, filed[0].2.as_deref()), (11, None));
    assert!(filed[0].3.as_deref().unwrap_or_default().contains("no Todo"));
}

#[tokio::test]
async fn on_gitea_the_issue_goes_in_the_organisations_board_column_by_its_id() {
    let host = Host::new().await;
    let ran = host.run(host.queued("git/acme/portal").await).await;
    assert_eq!(ran.exit_code, Some(0), "{ran:?}");
    assert!(ran.output.starts_with("Filed git/acme/portal#11"), "{}", ran.output);
    assert_eq!(host.fake.with(|s| s.placed.clone()), [(911, 70)]);
    assert_eq!(host.heard("GET orgs/acme/projects/1/columns"), 1);
    // A user's board shows only to that user, and the host's account is its own.
    host.fake.with(|s| s.repos.insert("ann/notes".into(), "private"));
    let ran = host.run(host.queued("git/ann/notes").await).await;
    let output = &ran.output;
    assert!(output.contains("Gitea shows a user's board only to that user"), "{output}");
}

#[tokio::test]
async fn a_token_the_host_refuses_files_nothing() {
    let host = Host::new().await;
    std::fs::write(host.secrets.join("board-github"), "wrong").unwrap();
    let ran = host.run(host.queued("github/acme/portal").await).await;
    let error = ran.error.unwrap_or_default();
    assert!(error.contains("refuses the token (401 Unauthorized): Bad credentials"), "{error}");
    assert!(error.ends_with("nothing was filed"), "{error}");
}

/// Against the lab's Gitea, named by `CS_GITEA_LAB` (`http://127.0.0.1:3300`), with org `acme`,
/// its private `portal` and public `site`, the org's board 1 with a column Todo, and the token of
/// the host's account in the file `CS_GITEA_TOKEN` names: `cargo test -- --ignored board::`.
#[tokio::test]
#[ignore]
async fn a_real_gitea_takes_the_issue_into_todo_and_a_public_repository_none() {
    let lab = std::env::var("CS_GITEA_LAB").expect("CS_GITEA_LAB names the lab's Gitea");
    let file = std::env::var("CS_GITEA_TOKEN").expect("CS_GITEA_TOKEN names the token's file");
    let token = std::fs::read_to_string(file).unwrap();
    let board = format!("{lab}/acme/-/projects/1");
    let connectors = json!({ "board": { "type": "board",
        "hosts": { "git": { "kind": "gitea", "url": lab, "token": { "secret": "board-gitea" } } },
        "repos": { "git/acme/portal": { "board": board }, "git/acme/site": { "board": board } }
    } });
    let host = Host::with(Fake::default(), &connectors, &[("board-gitea", &token)]).await;
    let refused = host.run(host.queued("git/acme/site").await).await;
    let error = refused.error.unwrap_or_default();
    assert!(error.starts_with("acme/site is public"), "{error}");
    let started = host.queued("git/acme/portal").await;
    let ran = host.run(started.clone()).await;
    assert_eq!(ran.exit_code, Some(0), "{ran:?}");
    assert!(ran.output.contains("It is on the board in Todo"), "{}", ran.output);
    let filed = host.filed().await;
    let number = filed[0].1;
    let again = host.run(started).await;
    let output = &again.output;
    assert!(output.starts_with(&format!("git/acme/portal#{number} was filed already")), "{output}");
    let repo = host.state.repo();
    let Some(Connector::Board(board)) = repo.connectors.get("board") else { unreachable!() };
    let api = Api::new(&board.hosts["git"], token.trim().to_string()).unwrap();
    let columns = api.get("orgs/acme/projects/1/columns").await.unwrap();
    let todo = columns.as_array().unwrap().iter().find(|c| c["title"] == "Todo").unwrap();
    let path = format!("orgs/acme/projects/1/columns/{}/issues", todo["id"]);
    let listed = api.get(&path).await.unwrap();
    let numbers: Vec<i64> =
        listed.as_array().unwrap().iter().filter_map(|i| i["number"].as_i64()).collect();
    assert!(numbers.contains(&number), "{numbers:?} holds #{number}");
}

#[test]
fn a_board_is_named_by_its_pages_address() {
    let host = |value: Value| -> GitHost { serde_json::from_value(value).unwrap() };
    let github = host(json!({ "kind": "github", "token": { "secret": "t" } }));
    let gitea = host(json!({ "kind": "gitea", "url": "https://git.example.com/",
                             "token": { "secret": "t" } }));
    let view = "https://github.com/users/ann/projects/3/views/1?layout=board";
    assert_eq!(board_at(&github, view), None, "a view is no board");
    assert_eq!(
        board_at(&github, "https://github.com/users/ann/projects/3?pane=info"),
        Some(BoardAt::GitHub { org: false, login: "ann".into(), number: 3 })
    );
    assert_eq!(
        board_at(&github, "https://github.com/orgs/acme/projects/12/"),
        Some(BoardAt::GitHub { org: true, login: "acme".into(), number: 12 })
    );
    assert_eq!(board_at(&github, "https://github.com/orgs/acme/projects/0"), None);
    assert_eq!(board_at(&github, "https://gitlab.com/orgs/acme/projects/1"), None);
    assert_eq!(
        board_at(&gitea, "https://Git.Example.com/acme/-/projects/4"),
        Some(BoardAt::Gitea { owner: "acme".into(), repo: None, id: 4 })
    );
    assert_eq!(
        board_at(&gitea, "https://git.example.com/acme/portal/projects/5"),
        Some(BoardAt::Gitea { owner: "acme".into(), repo: Some("portal".into()), id: 5 })
    );
    assert_eq!(board_at(&gitea, "https://git.example.com.evil/acme/-/projects/4"), None);
    assert_eq!(gitea.api(), "https://git.example.com");
    assert_eq!(github.api(), "https://api.github.com");
    assert_eq!(repo_parts("github/acme/portal"), Some(("github", "acme", "portal")));
    for bad in ["github/acme", "github/acme/portal/x", "github/../portal", "github/acme/.git"] {
        assert_eq!(repo_parts(bad), None, "{bad}");
    }
    for todo in ["Todo", "To do", "📋 Backlog", "TO-DO"] {
        assert!(is_todo(todo), "{todo}");
    }
    assert!(!is_todo("Ready") && !is_todo("Todos"));
}

#[test]
fn connectors_json_names_each_repository_on_a_host_it_names_and_a_board_there() {
    let load = |board: Value| {
        let dir = tempfile::tempdir().unwrap();
        let mut all = json!({ "board": board });
        all["board"]["type"] = json!("board");
        std::fs::write(dir.path().join("connectors.json"), all.to_string()).unwrap();
        crate::connectors::load(dir.path()).map(|_| ()).map_err(|e| format!("{e:#}"))
    };
    let github = "https://github.com/orgs/acme/projects/1";
    let fine = json!({
        "hosts": { "github": { "kind": "github", "token": { "secret": "board-github" } } },
        "repos": { "github/acme/portal": { "board": github } } });
    assert_eq!(load(fine.clone()), Ok(()));
    let cases = [
        (json!({ "github/acme": { "board": github } }), "is no <host>/<owner>/<repo>"),
        (json!({ "gitlab/acme/portal": { "board": github } }), "which hosts does not name"),
        (
            json!({ "github/acme/portal": { "board": "https://github.com/acme/portal" } }),
            "is no board's address",
        ),
    ];
    for (repos, says) in cases {
        let mut board = fine.clone();
        board["repos"] = repos;
        let error = load(board).unwrap_err();
        assert!(error.contains(says), "{error}");
    }
    let mut gitea = fine.clone();
    gitea["hosts"]["git"] = json!({ "kind": "gitea", "token": { "secret": "t" } });
    assert!(load(gitea).unwrap_err().contains("a Gitea host needs its url"));
    let mut plain = fine.clone();
    plain["hosts"]["github"]["url"] = json!("http://ghe.example.com/api/v3");
    assert!(load(plain).unwrap_err().contains("use https"));
    let mut other = fine.clone();
    other["hosts"]["git"] =
        json!({ "kind": "gitea", "url": "https://git.example.com", "token": { "secret": "t" } });
    let site = "https://git.example.com/acme/site/projects/2";
    other["repos"] = json!({ "git/acme/portal": { "board": site } });
    assert!(load(other).unwrap_err().contains("is another repository's"));
}
