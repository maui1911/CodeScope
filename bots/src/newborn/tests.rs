use std::sync::atomic::{AtomicBool, Ordering};

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use serde_json::Value;
use tempfile::TempDir;
use tokio::sync::watch;
use tower::ServiceExt;

use super::*;
use crate::api::{self, AppState};
use crate::config::tests::write_repo;
use crate::db::Db;
use crate::git::tests::{commit_all, owner_commit};
use crate::git::{Author, Change as GitChange};
use crate::remote::Access;
use crate::store::parse_ref;
use crate::sync::{self, Places};

const NOW: Millis = 1_800_000_000_000;

/// A host that syncs its clone with a remote, as `serve` runs it.
pub(crate) struct Host {
    pub dir: TempDir,
    pub remote: Git,
    pub owner: Git,
    pub clone: Git,
    pub state: AppState,
    token: String,
    _stop: watch::Sender<bool>,
}

impl Host {
    pub async fn new() -> Self {
        Host::with_remote(true).await
    }

    pub async fn with_remote(kept: bool) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let at = |name: &str| {
            let path = dir.path().join(name);
            std::fs::create_dir_all(&path).unwrap();
            path
        };
        let remote = Git::new(at("remote"));
        remote.run(&["init", "-q", "--bare", "-b", "main"], None, &[]).unwrap();
        write_repo(&at("owner"));
        let owner = commit_all(&at("owner"));
        let url = at("remote").to_string_lossy().into_owned();
        owner.run(&["remote", "add", "origin", &url], None, &[]).unwrap();
        owner.push("origin", "main", &owner.head().unwrap(), &[]).unwrap();
        let clone = Git::new(at("clone"));
        clone.run(&["clone", "-q", &url, "."], None, &[]).unwrap();
        if !kept {
            clone.run(&["remote", "remove", "origin"], None, &[]).unwrap();
        }
        let repo = Repo::at(&clone, &clone.head().unwrap()).unwrap();
        let db = Db::open(&dir.path().join("host.db")).unwrap();
        let head = clone.head().unwrap();
        db.write(move |tx| sync::describe_from(tx, &head)).await.unwrap();
        let state = AppState::new(db, repo, Arc::new(|| NOW));
        let places = Places { access: Access::default(), secrets: at("secrets") };
        let (stop, stopping) = watch::channel(false);
        tokio::spawn(sync::run(state.clone(), places, None, stopping));
        let mut host = Host {
            dir,
            remote,
            owner,
            clone,
            state,
            token: String::new(),
            _stop: stop,
        };
        host.token = host.pair("read,chat,approve").await;
        host
    }

    pub async fn pair(&self, scopes: &'static str) -> String {
        let code = self
            .state
            .db
            .write(move |tx| crate::devices::create_code(tx, None, scopes, NOW))
            .await
            .unwrap();
        let body = json!({ "code": code });
        let (status, paired) = self.call(Method::POST, "/v1/pair", "", Some(body)).await;
        assert_eq!(status, StatusCode::OK, "{paired}");
        paired["token"].as_str().unwrap().to_string()
    }

    pub async fn call(
        &self,
        method: Method,
        path: &str,
        token: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let request = Request::builder()
            .method(method)
            .uri(path)
            .header("authorization", format!("Bearer {token}"))
            .header("content-type", "application/json")
            .body(body.map_or(Body::empty(), |body| Body::from(body.to_string())))
            .unwrap();
        let response = api::router(self.state.clone()).oneshot(request).await.unwrap();
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await.unwrap();
        (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    pub async fn make(&self, body: Value) -> (StatusCode, Value) {
        self.call(Method::POST, "/v1/bots", &self.token, Some(body)).await
    }

    pub async fn remove(&self, id: &str) -> (StatusCode, Value) {
        self.call(Method::DELETE, &format!("/v1/bots/{id}"), &self.token, None).await
    }

    pub async fn get(&self, path: &str) -> Value {
        self.call(Method::GET, path, &self.token, None).await.1
    }

    pub async fn post(&self, path: &str, body: Value) -> (StatusCode, Value) {
        self.call(Method::POST, path, &self.token, Some(body)).await
    }

    /// The owner commits `files` at the remote, and the host follows.
    pub async fn owner_writes(&self, files: &[(&str, Option<&str>)]) {
        let parent = self.owner.fetch("origin", "main", &[]).unwrap();
        let commit = owner_commit(&self.owner, &parent, files);
        self.owner.push("origin", "main", &commit, &[]).unwrap();
        for _ in 0..200 {
            self.state.sync_now();
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            if self.state.repo().commit.as_deref() == Some(commit.as_str()) {
                return;
            }
        }
        panic!("the host does not serve {commit}");
    }

    pub fn pushed(&self) -> String {
        self.remote.head().unwrap()
    }

    pub fn at_remote(&self, path: &str) -> Option<String> {
        self.remote.read(&self.pushed(), path).unwrap()
    }

    /// How many rows `sql` counts.
    pub async fn count(&self, sql: &'static str) -> i64 {
        self.state
            .db
            .read(move |conn| Ok(conn.query_row(sql, [], |row| row.get(0))?))
            .await
            .unwrap()
    }

    /// Syncs until `sql` counts `rows`.
    pub async fn until(&self, sql: &'static str, rows: i64) {
        for _ in 0..200 {
            self.state.sync_now();
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            if self.count(sql).await == rows {
                return;
            }
        }
        assert_eq!(self.count(sql).await, rows, "{sql}");
    }
}

fn herald() -> Newborn {
    Newborn { name: "Herald".into(), purpose: None, by_default: false }
}

pub(crate) fn code(body: &Value) -> &str {
    body["error"]["code"].as_str().unwrap_or_default()
}

/// A change that writes `path`, after `first` ran once.
fn writing(
    path: &'static str,
    text: &'static str,
    first: impl Fn() + Send + Sync + 'static,
) -> Change {
    let ran = AtomicBool::new(false);
    Arc::new(move |_: &Git, _: &str| {
        if !ran.swap(true, Ordering::SeqCst) {
            first();
        }
        Ok(Ok(Edit {
            files: vec![(path.to_string(), Some(text.to_string()))],
            bot: ("Herald".into(), "herald".into()),
            message: "bot(herald): a change\n".into(),
        }))
    })
}

#[tokio::test]
async fn a_new_bot_is_a_commit_at_the_remote_and_speaks_first_in_its_chat() {
    let host = Host::new().await;
    let asked = json!({ "name": " Herald ", "client_id": "a-word-of-the-devices" });
    let before = host.pushed();
    let (status, made) = host.make(asked.clone()).await;
    assert_eq!(status, StatusCode::CREATED, "{made}");
    assert_eq!(made["bot"], "herald");

    let config: Value =
        serde_json::from_str(&host.at_remote("bots/herald/bot.json").unwrap()).unwrap();
    let wants = json!({ "name": "Herald", "purpose": PURPOSE, "backend": { "agent": "claude" } });
    assert_eq!(config, wants);
    assert_eq!(host.at_remote("bots/herald/SOUL.md"), None);
    let info = host.remote.info(&host.pushed()).unwrap();
    assert_eq!((info.author_name.as_str(), info.parents), ("Herald", 1));
    assert!(info.message.starts_with("bot(herald): new bot\n\nAccepted-By: "), "{info:?}");
    assert!(!info.message.contains("a-word-of-the-devices"), "{info:?}");
    let changed = ["diff", "--name-status", &before, &host.pushed()];
    assert_eq!(host.remote.run(&changed, None, &[]).unwrap(), "A\tbots/herald/bot.json");

    let served = host.state.repo();
    let bot = &served.bots["herald"];
    assert!(bot.config.actions.is_empty() && bot.watches.is_empty() && !bot.soul);
    assert!(bot.config.reach.reads.is_empty() && bot.config.reach.ssh.is_empty());
    let listed = host.get("/v1/bots").await;
    let new: Vec<_> = listed["bots"].as_array().unwrap().iter().map(|b| &b["new"]).collect();
    assert_eq!(new, [true, true], "neither has a SOUL.md: {listed}");

    let case = host.get(&format!("/v1/cases/{}", made["case"].as_str().unwrap())).await;
    assert_eq!(case["bot"], "herald", "{case}");
    assert_eq!((&case["kind"], &case["tainted"]), (&json!("chat"), &json!(false)), "{case}");
    assert_eq!(case["title"], "Getting to know Herald");
    let queued = "SELECT COUNT(*) FROM wakes WHERE bot = 'herald' AND status = 'queued'";
    assert_eq!(host.count(queued).await, 1);

    let pushed = host.pushed();
    assert_eq!(host.make(asked).await, (StatusCode::CREATED, made), "asked again");
    assert_eq!(host.pushed(), pushed);
    let said = "SELECT COUNT(*) FROM events WHERE external_id LIKE 'repo/policy/%'";
    assert_eq!(host.count(said).await, 1, "a change of policy is never silent");
}

#[tokio::test]
async fn what_the_owner_wants_is_their_first_message() {
    let host = Host::new().await;
    // The same client_id as a message's is another thing.
    let chat = json!({ "bot": "sentinel", "text": "Hi.", "client_id": "1" });
    host.post("/v1/cases", chat).await;
    let asked = json!({ "name": "Herald", "note": "The news, daily.", "client_id": "1" });
    let (_, made) = host.make(asked).await;
    let case = parse_ref("c", made["case"].as_str().unwrap()).unwrap();
    let events = host
        .state
        .db
        .read(move |conn| {
            let sql = "SELECT e.origin, e.body FROM case_events ce
                       JOIN events e ON e.id = ce.event_id WHERE ce.case_id = ?1 ORDER BY e.id";
            let mut stmt = conn.prepare(sql)?;
            let rows = stmt.query_map([case], |row| Ok((row.get(0)?, row.get(1)?)))?;
            Ok(rows.collect::<rusqlite::Result<Vec<(String, String)>>>()?)
        })
        .await
        .unwrap();
    let said = |origin: &str, body: &str| (origin.to_string(), body.to_string());
    assert_eq!(events, [said("machine", ""), said("owner", "The news, daily.")]);
    let wakes = "SELECT COUNT(*) FROM wakes WHERE bot = 'herald'";
    assert_eq!(host.count(wakes).await, 1, "one wake for both");
}

#[tokio::test]
async fn a_bot_is_made_only_by_a_device_that_may_and_under_a_name_of_its_own() {
    let host = Host::new().await;
    let pushed = host.pushed();
    let chats = host.pair("read,chat").await;
    let asked = Some(json!({ "name": "Herald" }));
    let (status, _) = host.call(Method::POST, "/v1/bots", &chats, asked).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = host.call(Method::DELETE, "/v1/bots/sentinel", &chats, None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let (status, body) = host.make(json!({ "name": "sentinel" })).await;
    assert_eq!((status, code(&body)), (StatusCode::CONFLICT, "bot_exists"), "{body}");
    for name in ["", "…", "two\nlines", "# Heading", &"x".repeat(41)] {
        let (status, body) = host.make(json!({ "name": name })).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{name:?}: {body}");
    }
    assert_eq!(host.pushed(), pushed);
}

#[test]
fn a_name_gives_an_id_that_the_repo_takes() {
    for (name, id) in [
        ("Herald", "herald"),
        ("My  Books 2!", "my-books-2"),
        ("-- Zoë", "zo"),
        ("An assistant with quite a long name", "an-assistant-with-quite-a-long-n"),
    ] {
        assert_eq!(slug(name), id);
        assert!(is_bot_id(id), "{id}");
    }
}

#[tokio::test]
async fn a_change_goes_on_top_of_what_came_in_meanwhile_on_either_side() {
    let host = Host::new().await;
    // The remote moves on after the host last looked.
    let owner = host.owner.clone();
    let files = [("bots/sentinel/SOUL.md", Some("I watch."))];
    let change = writing("bots/sentinel/notes.md", "one\n", move || {
        let parent = owner.fetch("origin", "main", &[]).unwrap();
        let commit = owner_commit(&owner, &parent, &files);
        owner.push("origin", "main", &commit, &[]).unwrap();
    });
    host.state.change_repo(change).await.unwrap().unwrap();
    assert_eq!(host.at_remote("bots/sentinel/SOUL.md").as_deref(), Some("I watch."));
    assert_eq!(host.at_remote("bots/sentinel/notes.md").as_deref(), Some("one\n"));
    assert!(host.state.repo().bots["sentinel"].soul);

    // A bot remembers something while the host pushes.
    let clone = host.clone.clone();
    let change = writing("bots/sentinel/notes.md", "two\n", move || {
        let memory = GitChange {
            parent: &clone.head().unwrap(),
            path: "bots/sentinel/MEMORY.md",
            content: "- a fact\n",
            author: Author { name: "Sentinel", email: "sentinel@codescope-bots.invalid" },
            message: "memory(sentinel): remember in MEMORY.md\n",
            at: NOW,
        };
        clone.commit(&memory).unwrap();
    });
    host.state.change_repo(change).await.unwrap().unwrap();
    assert_eq!(host.at_remote("bots/sentinel/notes.md").as_deref(), Some("two\n"));
    assert_eq!(host.at_remote("bots/sentinel/MEMORY.md").as_deref(), Some("- a fact\n"));
    assert_eq!(host.clone.head().unwrap(), host.pushed());
}

#[tokio::test]
async fn a_change_that_does_not_load_or_cannot_be_pushed_leaves_nothing_behind() {
    let host = Host::new().await;
    let (head, pushed) = (host.clone.head().unwrap(), host.pushed());
    let broken = writing("bots/herald/bot.json", "{ \"name\": 1 }", || {});
    let refused = host.state.change_repo(broken).await.unwrap().unwrap_err();
    assert_eq!(refused.code, "repo_refused", "{refused:?}");

    std::fs::rename(host.dir.path().join("remote"), host.dir.path().join("away")).unwrap();
    let (status, body) = host.make(json!({ "name": "Herald" })).await;
    assert_eq!((status, code(&body)), (StatusCode::CONFLICT, "not_pushed"), "{body}");
    let why = &body["error"]["message"];
    assert_eq!(why, "The host could not push to the bots repo. Its log says why.");
    assert_eq!(host.count("SELECT COUNT(*) FROM log WHERE type = 'repo.not_pushed'").await, 1);
    std::fs::rename(host.dir.path().join("away"), host.dir.path().join("remote")).unwrap();

    assert_eq!((host.clone.head().unwrap(), host.pushed()), (head, pushed));
    assert!(!host.state.repo().bots.contains_key("herald"));
    assert_eq!(host.count("SELECT COUNT(*) FROM cases WHERE bot = 'herald'").await, 0);
}

#[tokio::test]
async fn a_clone_without_a_remote_takes_the_change_itself() {
    let host = Host::with_remote(false).await;
    let (status, made) = host.make(json!({ "name": "Herald" })).await;
    assert_eq!(status, StatusCode::CREATED, "{made}");
    let head = host.clone.head().unwrap();
    assert!(host.clone.read(&head, "bots/herald/bot.json").unwrap().is_some());
    let said = "SELECT COUNT(*) FROM events WHERE external_id LIKE 'repo/policy/%'";
    assert_eq!(host.count(said).await, 1);

    // As when the host stopped before it told of the commit: the next round does.
    let commit = owner_commit(&host.clone, &head, &[("bots/herald/bot.json", None)]);
    host.clone.move_head(&head, &commit).unwrap();
    host.until(said, 2).await;
}

#[tokio::test]
async fn a_request_cut_short_after_the_push_finds_its_bot_under_any_name() {
    let host = Host::new().await;
    let device = host
        .state
        .db
        .read(|conn| Ok(conn.query_row("SELECT id FROM devices", [], |r| r.get::<_, String>(0))?))
        .await
        .unwrap();
    let change = make(herald(), BTreeSet::new(), "me", &format!("{device}/x"));
    assert_eq!(host.state.change_repo(change).await.unwrap().unwrap().bot, "herald");
    let pushed = host.pushed();

    let (status, made) = host.make(json!({ "name": "Scout", "client_id": "x" })).await;
    assert_eq!((status, &made["bot"]), (StatusCode::CREATED, &json!("herald")), "{made}");
    assert_eq!(host.pushed(), pushed);
    let case = host.get(&format!("/v1/cases/{}", made["case"].as_str().unwrap())).await;
    assert_eq!(case["title"], "Getting to know Herald");
}

#[tokio::test]
async fn a_change_is_refused_only_for_what_the_remote_has_now() {
    let host = Host::new().await;
    host.make(json!({ "name": "Herald" })).await;
    // Both wait for the same round, and the remote moves on after it.
    let owner = host.owner.clone();
    let first: Change = Arc::new(move |_: &Git, _: &str| {
        let parent = owner.fetch("origin", "main", &[]).unwrap();
        let commit = owner_commit(&owner, &parent, &[("bots/herald/bot.json", None)]);
        owner.push("origin", "main", &commit, &[]).unwrap();
        Ok(Err(Refused::new("repo_refused", "Not this one.")))
    });
    let taken = BTreeSet::from(["herald".to_string()]);
    let second = make(herald(), taken, "me", "d/1");
    let (_, made) =
        tokio::join!(host.state.change_repo(first), host.state.change_repo(second));
    assert_eq!(made.unwrap().unwrap().bot, "herald-2");
}

#[tokio::test]
async fn a_bot_the_owner_took_out_of_git_leaves_its_id_to_no_one() {
    let host = Host::new().await;
    host.make(json!({ "name": "Herald" })).await;
    // The host still serves it while the remote is without it.
    let parent = host.owner.fetch("origin", "main", &[]).unwrap();
    let commit = owner_commit(&host.owner, &parent, &[("bots/herald/bot.json", None)]);
    host.owner.push("origin", "main", &commit, &[]).unwrap();
    let (_, again) = host.make(json!({ "name": "Herald" })).await;
    assert_eq!(again["bot"], "herald-2", "{again}");
}

#[tokio::test]
async fn a_removed_bot_leaves_its_cases_to_read_and_its_id_to_no_one() {
    let host = Host::new().await;
    let (_, made) = host.make(json!({ "name": "Herald" })).await;
    let case = format!("/v1/cases/{}", made["case"].as_str().unwrap());

    let (status, body) = host.remove("sentinel").await;
    assert_eq!((status, code(&body)), (StatusCode::CONFLICT, "default_bot"), "{body}");
    assert_eq!(host.remove("nobody").await.0, StatusCode::NOT_FOUND);
    let set = |status: &'static str| {
        host.state.db.write(move |tx| {
            tx.execute("UPDATE wakes SET status = ?1 WHERE bot = 'herald'", [status])?;
            Ok(())
        })
    };
    set("running").await.unwrap();
    let (status, body) = host.remove("herald").await;
    assert_eq!((status, code(&body)), (StatusCode::CONFLICT, "bot_working"), "{body}");
    set("queued").await.unwrap();

    std::fs::rename(host.dir.path().join("remote"), host.dir.path().join("away")).unwrap();
    assert_eq!(code(&host.remove("herald").await.1), "not_pushed");
    std::fs::rename(host.dir.path().join("away"), host.dir.path().join("remote")).unwrap();
    let paused = "SELECT COUNT(*) FROM bot_state WHERE paused = 1";
    assert_eq!(host.count(paused).await, 0, "it works on when it could not go");

    assert_eq!(host.remove("herald").await, (StatusCode::NO_CONTENT, Value::Null));
    assert!(host.remote.files(&host.pushed(), "bots/herald").unwrap().is_empty());
    assert!(!host.state.repo().bots.contains_key("herald"));
    assert_eq!(host.get(&case).await["status"], "resolved");
    assert_eq!(host.count("SELECT COUNT(*) FROM wakes WHERE status = 'queued'").await, 0);
    assert_eq!(host.count(paused).await, 0);
    for (path, body) in [("reopen", json!({})), ("messages", json!({ "text": "Are you there?" }))] {
        let (status, body) = host.post(&format!("{case}/{path}"), body).await;
        assert_eq!((status, code(&body)), (StatusCode::CONFLICT, "bot_gone"), "{path}: {body}");
    }

    let (_, again) = host.make(json!({ "name": "Herald" })).await;
    assert_eq!(again["bot"], "herald-2", "the first one's cases are not its past");
    assert_eq!(host.state.repo().bots["herald-2"].config.name, "Herald");
}

#[tokio::test]
async fn requests_at_the_same_time_make_one_bot_each_and_share_no_past() {
    let host = Host::new().await;
    let asked = |name: &str| host.make(json!({ "name": name, "client_id": "x" }));
    let (one, two) = tokio::join!(asked("Herald"), asked("Scout"));
    assert_eq!(one, two, "one request, however it was repeated");
    assert_eq!(host.state.repo().bots.len(), 2);

    let id = one.1["bot"].as_str().unwrap().to_string();
    let name = host.state.repo().bots[&id].config.name.clone();
    let (gone, again) = tokio::join!(host.remove(&id), host.make(json!({ "name": name })));
    let again = again.1;
    match gone.0 {
        StatusCode::NO_CONTENT if again["bot"].is_string() => {
            assert_eq!(again["bot"], format!("{id}-2"));
        }
        _ => assert_eq!(code(&again), "bot_exists", "{again}"),
    }
}

#[tokio::test]
async fn no_wake_starts_on_a_bot_that_goes_and_its_pause_is_the_owners() {
    let host = Host::new().await;
    host.make(json!({ "name": "Herald" })).await;
    let repo = host.state.repo();
    host.state
        .db
        .write(move |tx| {
            let start = |tx: &Connection| {
                wakes::start_next(tx, &repo, &|_| true, NOW).unwrap().map(|wake| wake.bot)
            };
            hold(tx, "herald", "me")?.unwrap();
            assert_eq!(start(tx), None);
            let attach = wakes::start_attach(tx, &repo, "herald", None, NOW).unwrap_err();
            assert_eq!(attach.to_string(), "herald is being removed");
            wakes::set_paused(tx, "herald", true, NOW)?;
            recover(tx)?;
            assert!(open_removals(tx)?.contains("herald"), "the sync settles it");
            assert!(wakes::is_paused(tx, "herald")?, "the owner paused it meanwhile");
            wakes::set_paused(tx, "herald", false, NOW)?;
            assert_eq!(start(tx).as_deref(), Some("herald"));
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn a_removal_that_was_cut_short_is_finished_once_the_bot_is_gone() {
    let host = Host::new().await;
    host.make(json!({ "name": "Herald" })).await;
    host.make(json!({ "name": "Scout" })).await;
    // As after a push whose answer never came: the remote has it before the host gives up.
    let parent = host.owner.fetch("origin", "main", &[]).unwrap();
    let commit = owner_commit(&host.owner, &parent, &[("bots/herald/bot.json", None)]);
    host.owner.push("origin", "main", &commit, &[]).unwrap();
    host.state
        .db
        .write(|tx| {
            for id in ["herald", "scout"] {
                hold(tx, id, "me")?.unwrap();
            }
            let_go(tx, "herald")
        })
        .await
        .unwrap();
    let left = "SELECT COUNT(*) FROM host_meta WHERE key GLOB 'leaving/*'";
    host.until(left, 0).await;
    let open = "SELECT COUNT(*) FROM cases WHERE status != 'resolved' AND bot = ";
    let of = |bot: &str| -> &'static str { format!("{open}'{bot}'").leak() };
    assert_eq!(host.count(of("herald")).await, 0);
    assert_eq!(host.count(of("scout")).await, 1, "this one was never removed");
}

#[tokio::test]
async fn memory_kept_while_a_bot_is_removed_does_not_bring_its_folder_back() {
    let host = Host::new().await;
    host.make(json!({ "name": "Herald" })).await;
    let removal = remove("herald", "Herald", "me");
    let (clone, ran) = (host.clone.clone(), AtomicBool::new(false));
    let change: Change = Arc::new(move |git: &Git, head: &str| {
        let edit = removal(git, head);
        if !ran.swap(true, Ordering::SeqCst) {
            let memory = GitChange {
                parent: head,
                path: "bots/herald/memory/news.md",
                content: "- a fact\n",
                author: Author { name: "Herald", email: "herald@codescope-bots.invalid" },
                message: "memory(herald): remember in memory/news.md\n",
                at: NOW,
            };
            clone.commit(&memory).unwrap();
        }
        edit
    });
    host.state.change_repo(change).await.unwrap().unwrap();
    assert!(host.remote.files(&host.pushed(), "bots/herald").unwrap().is_empty());
    assert_eq!(host.clone.head().unwrap(), host.pushed());
}

#[tokio::test]
async fn a_bot_the_owner_undid_at_once_gets_no_chat() {
    let host = Host::new().await;
    // The remote answers the host's push with a commit that takes it back and adds a file.
    let hook = host.dir.path().join("remote/hooks/post-update");
    std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
    let script = "#!/bin/sh\n\
        export GIT_AUTHOR_NAME=o GIT_AUTHOR_EMAIL=o@x\n\
        export GIT_COMMITTER_NAME=o GIT_COMMITTER_EMAIL=o@x\n\
        blob=$(echo why | git hash-object -w --stdin)\n\
        add() { git ls-tree main~1; printf '100644 blob %s\\twhy.md\\n' $blob; }\n\
        undone=$(git commit-tree $(add | git mktree) -p main -m undo)\n\
        git update-ref refs/heads/main $undone\n";
    std::fs::write(&hook, script).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let (status, body) = host.make(json!({ "name": "Herald" })).await;
    assert_eq!((status, code(&body)), (StatusCode::CONFLICT, "not_served"), "{body}");
    assert_eq!(host.state.repo().commit, Some(host.pushed()));
    assert_eq!(host.at_remote("why.md").as_deref(), Some("why\n"));
    assert_eq!(host.count("SELECT COUNT(*) FROM cases WHERE bot = 'herald'").await, 0);
}

#[test]
fn the_interview_says_what_this_host_has() {
    let dir = tempfile::tempdir().unwrap();
    write_repo(dir.path());
    std::fs::write(dir.path().join("bots/sentinel/SOUL.md"), "I watch.").unwrap();
    let text = interview(&Repo::load(dir.path()).unwrap(), "herald");
    assert!(text.contains("other bots:\n- sentinel: Sentinel. Watches uptime.\n"), "{text}");
    assert!(text.contains("can wake a bot:\n- none\n"), "{text}");
    assert!(text.contains("- docker-ps: ssh {host} docker ps\n"), "{text}");
    assert!(text.contains("Actions a bot can be given:\n- none\n"), "{text}");
    assert!(text.contains("source code a bot can be let read:\n- none\n"), "{text}");

    let mut repo = Repo::load(dir.path()).unwrap();
    let mut bot = repo.bots["sentinel"].clone();
    bot.config.purpose = "x".repeat(1 << 20);
    for n in 0..LISTED {
        repo.bots.insert(format!("bot-{n}"), bot.clone());
    }
    let text = interview(&repo, "herald");
    assert!(text.len() < INTERVIEW.len() + 2 * LISTED * LINE_MAX, "{}", text.len());
    assert!(text.contains("- and more\n"));
}
