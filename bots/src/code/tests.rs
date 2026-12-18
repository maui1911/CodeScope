use super::*;
use crate::git::tests::{clone_with, commit_all};

const EXPORT: &str = "// Exports a list.\nfunction save(rows) {\n  return rows.slice(1);\n}\n";
const SECRET: &str = "kept-by-the-host-1234";

struct Trial {
    state: AppState,
    /// The repository the code comes from.
    portal: tempfile::TempDir,
    bots: tempfile::TempDir,
    kept: tempfile::TempDir,
}

/// A host whose Pam may read the code of `portal`, which holds `files`, and not that of `infra`.
fn host(files: &[(&str, &str)]) -> Trial {
    let (portal, _) = clone_with(files);
    let (bots, kept) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    crate::config::tests::write_repo(bots.path());
    let at = bots.path().join("host.json");
    let mut host: Value = serde_json::from_str(&std::fs::read_to_string(&at).unwrap()).unwrap();
    let url = portal.path().to_string_lossy().replace('\\', "/");
    host["repos"] = json!({ "portal": { "url": url }, "infra": { "url": url } });
    std::fs::write(&at, host.to_string()).unwrap();
    let pam = bots.path().join("bots/product");
    std::fs::create_dir_all(&pam).unwrap();
    let config = json!({ "name": "Pam", "purpose": "P", "backend": { "agent": "claude" },
                         "reach": { "code": ["portal"] } });
    std::fs::write(pam.join("bot.json"), config.to_string()).unwrap();
    let db = crate::db::Db::open(&kept.path().join("bots.db")).unwrap();
    let repo = Repo::load(bots.path()).unwrap();
    let state = AppState::new(db, repo, Arc::new(crate::time::now));
    state.set_secrets_dir(kept.path().join("secrets"));
    state.copies().set_dir(kept.path().join("code"));
    Trial { state, portal, bots, kept }
}

impl Trial {
    async fn look(&self, arguments: Value) -> Result<Looked, String> {
        let repo = self.state.repo();
        let policy = Policy::new(&repo.bots["product"], &repo, &[SECRET.to_string()]);
        read(&self.state, "product", &policy, &arguments).await
    }

    async fn text(&self, arguments: Value) -> String {
        self.look(arguments).await.unwrap().text
    }

    fn copies(&self) -> BTreeSet<std::ffi::OsString> {
        let all = std::fs::read_dir(self.kept.path().join("code")).unwrap();
        all.flatten().map(|entry| entry.file_name()).collect()
    }

    /// Has the copies count as old.
    fn forget(&self) {
        self.state.copies().fetched.lock().unwrap().clear();
    }
}

fn portal() -> Trial {
    let many: String = (1..=30).map(|n| format!("export {n}\n")).collect();
    host(&[
        ("README.md", "# Portal\n"),
        ("src/export.js", EXPORT),
        ("src/deep/er.js", "let token = null;\n"),
        ("src/many.txt", &many),
        ("logo.bin", "a\0b"),
        ("empty.txt", ""),
        ("settings.txt", &format!("one\nkey is {SECRET}\n")),
    ])
}

#[tokio::test]
async fn a_bot_searches_reads_and_lists() {
    let trial = portal();
    let found = trial.look(json!({ "repo": "portal", "search": "SAVE\\(" })).await.unwrap();
    assert!(found.text.contains("src/export.js:2: function save(rows) {"), "{}", found.text);
    assert!(found.text.starts_with("portal at commit "), "{}", found.text);
    assert!(found.outside && !found.failed);

    let read = json!({ "repo": "portal", "path": "src/export.js", "from": 3 });
    let read = trial.look(read).await.unwrap();
    assert!(read.text.ends_with("\n3\t  return rows.slice(1);\n4\t}\n"), "{}", read.text);
    assert_eq!(read.command.as_deref(), Some("code portal src/export.js from=3"));

    let all = trial.text(json!({ "repo": "portal" })).await;
    assert!(all.contains("\nsrc/deep/er.js\nsrc/export.js\n"), "{all}");
    let below = trial.text(json!({ "repo": "portal", "path": "./src/deep/" })).await;
    assert!(below.ends_with("\n\ner.js\n"), "{below}");
}

#[tokio::test]
async fn a_search_that_is_no_pattern_is_for_the_text() {
    let trial = portal();
    let found = trial.text(json!({ "repo": "portal", "search": "save(" })).await;
    assert!(found.contains("src/export.js:2:"), "{found}");
    let none = trial.look(json!({ "repo": "portal", "search": "nowhere" })).await.unwrap();
    assert_eq!(none.text, "Nothing in portal matches \"nowhere\".");
    assert!(!none.outside, "it holds nothing of the repository");
    let at = json!({ "repo": "portal", "search": "export", "path": "README.md" });
    assert!(trial.text(at).await.starts_with("Nothing in portal"));
    // Not an option of git's.
    let option = trial.text(json!({ "repo": "portal", "search": "--help" })).await;
    assert!(option.starts_with("Nothing in portal"), "{option}");
}

#[tokio::test]
async fn one_file_hides_no_other_in_a_search() {
    let trial = portal();
    let found = trial.text(json!({ "repo": "portal", "search": "export" })).await;
    assert_eq!(found.matches("src/many.txt:").count(), IN_ONE_FILE, "{found}");
    assert!(found.contains("[src/many.txt has more; search in it alone]"), "{found}");
    assert!(found.contains("src/export.js:1:"), "{found}");
    let alone = json!({ "repo": "portal", "search": "export", "path": "src/many.txt" });
    let alone = trial.text(alone).await;
    assert_eq!(alone.matches("src/many.txt:").count(), 30, "{alone}");
}

#[tokio::test]
async fn only_the_repositories_its_owner_ticked() {
    let trial = portal();
    for repo in ["infra", "git/acme/portal", ".."] {
        let why = trial.look(json!({ "repo": repo })).await.unwrap_err();
        assert!(why.contains("those are: portal"), "{why}");
    }
    assert!(!trial.kept.path().join("code").exists(), "nothing was fetched");
}

#[tokio::test]
async fn a_path_stays_in_the_repository() {
    let trial = portal();
    for path in ["../secrets", "/etc/passwd", "src/../../x", "a\nb", "/"] {
        let why = trial.look(json!({ "repo": "portal", "path": path })).await.unwrap_err();
        assert!(why.contains("from the top of the repository"), "{path:?}: {why}");
    }
    for path in ["nope.js", ":(top)src", "src/*.js", "--help"] {
        let why = trial.look(json!({ "repo": "portal", "path": path })).await.unwrap_err();
        assert!(why.starts_with("portal has no "), "{path:?}: {why}");
    }
}

#[tokio::test]
async fn what_is_no_text_is_refused_and_an_empty_file_says_so() {
    let trial = portal();
    let why = trial.look(json!({ "repo": "portal", "path": "logo.bin" })).await.unwrap_err();
    assert_eq!(why, "\"logo.bin\" holds no text");
    let empty = trial.text(json!({ "repo": "portal", "path": "empty.txt" })).await;
    assert!(empty.ends_with("[the file is empty]\n"), "{empty}");
    let past = json!({ "repo": "portal", "path": "README.md", "from": 9 });
    assert_eq!(trial.look(past).await.unwrap_err(), "\"README.md\" has 1 lines");
    for bad in [
        json!({ "repo": "portal", "search": "a", "from": 2 }),
        json!({ "repo": "portal", "search": " " }),
        json!({ "repo": "portal", "search": "a\nb" }),
        json!({ "repo": "portal", "path": "README.md", "from": 0 }),
        json!({ "repo": "portal", "branch": "x" }),
        json!({ "repo": "portal", "from": "1".repeat(70_000) }),
    ] {
        let why = trial.look(bad.clone()).await.unwrap_err();
        assert!(why.len() < 1_000, "{why}");
    }
}

#[tokio::test]
async fn a_secret_of_the_hosts_or_one_in_the_code_stays_out() {
    let key = format!("token = \"ghp_{}\"\n", "a1B2".repeat(9));
    let trial = host(&[("a.txt", &format!("one\nkey is {SECRET}\n{key}"))]);
    let text = trial.text(json!({ "repo": "portal", "path": "a.txt" })).await;
    assert!(!text.contains(SECRET) && !text.contains("ghp_"), "{text}");
    assert!(text.contains("held back"), "{text}");
    // A match would tell the bot that its guess of the next character is right.
    for guess in ["key is", "kept-by-the-h", "ghp_a1", "token"] {
        let text = trial.text(json!({ "repo": "portal", "search": guess })).await;
        assert!(text.starts_with("Nothing in portal matches"), "{text}");
    }
    let text = trial.text(json!({ "repo": "portal", "search": "one|key" })).await;
    assert!(text.ends_with("\n\na.txt:1: one\n"), "{text}");
}

#[tokio::test]
async fn no_line_of_a_private_key_gets_out() {
    let part = "MIIEvQIBADANBgkqhkiG9w0BAQEFAASC";
    let key = format!("-----BEGIN PRIVATE KEY-----\n{part}\nAAAA\n-----END PRIVATE KEY-----");
    let cut = format!("-----BEGIN RSA PRIVATE KEY-----\n{part}\n{part}\n\nafter\n");
    let on_one = key.replace('\n', "\\n");
    let trial = host(&[
        ("key.pem", &format!("before\n{key}\nafter\n")),
        ("cut.txt", &cut),
        ("one.json", &format!("{{ \"key\": \"{on_one}\" }}\nafter\n")),
    ]);
    for path in ["key.pem", "cut.txt", "one.json"] {
        let text = trial.text(json!({ "repo": "portal", "path": path })).await;
        assert!(!text.contains("MIIE") && !text.contains("AAAA"), "{path}: {text}");
        assert!(text.contains("\tafter\n") && text.contains("held back"), "{path}: {text}");
    }
    let found = trial.text(json!({ "repo": "portal", "search": "MIIE|AAAA|after" })).await;
    assert!(!found.contains("MIIE") && !found.contains("AAAA"), "{found}");
    assert_eq!(found.matches(": after\n").count(), 3, "{found}");
}

#[test]
fn a_line_break_in_a_name_hides_no_file_from_what_is_held_back() {
    let found = "c0:cert\nprod.pem\x002\0MIIE\nc0:b.txt\x007\0one\0two\n".to_string();
    let seen = std::cell::RefCell::new(vec![]);
    let mut page = Page::new(String::new());
    let held = |path: &str, number: usize, _: &str| {
        seen.borrow_mut().push((path.to_string(), number));
        path.ends_with(".pem")
    };
    assert!(found_lines(&mut page, "c0", &(found, false), false, &held));
    assert_eq!(*seen.borrow(), [("cert\nprod.pem".to_string(), 2), ("b.txt".to_string(), 7)]);
    assert!(page.text.starts_with("b.txt:7: one"), "{}", page.text);
}

#[tokio::test]
async fn what_git_could_not_write_whole_or_show_whole_stays_out() {
    let many = "a needle in a line of some length, over and over\n".repeat(TAKEN_MAX / 60);
    let key = format!("-----BEGIN PRIVATE KEY-----\nkeyed\n{many}{many}");
    let cut = format!("needle {SECRET}\n").repeat(TAKEN_MAX / 20);
    let trial = host(&[("large.txt", &key), ("secret.txt", &cut), ("z.txt", "here\n")]);
    let looks = [("keyed", "large.txt"), ("nowhere", "large.txt"), ("needle", "secret.txt")];
    for (search, path) in looks {
        let text = trial.text(json!({ "repo": "portal", "search": search, "path": path })).await;
        assert!(text.starts_with("Nothing in portal matches"), "{text}");
    }
    assert!(trial.text(json!({ "repo": "portal", "search": "here" })).await.contains("z.txt:1:"));
}

#[tokio::test]
async fn a_search_that_git_cut_off_gives_whole_lines() {
    let line = format!("needle {SECRET}");
    let trial = host(&[("a.txt", &format!("{line}\n").repeat(TAKEN_MAX / 20))]);
    trial.look(json!({ "repo": "portal" })).await.unwrap();
    let copies = std::fs::read_dir(trial.kept.path().join("code")).unwrap();
    let git = Git::new(copies.flatten().next().unwrap().path());
    let commit = git.run(&["rev-parse", COPY], None, &[]).unwrap();
    let until = Instant::now() + LOOKING;
    let (found, more) = search_in(&git, &commit, "needle", "", until).unwrap().unwrap();
    assert!(more);
    let mut rest = found.as_str();
    while let Some((path, number, text, after)) = first_match(rest) {
        assert_eq!((below(path, &commit), text), ("a.txt", line.as_str()), "at {number}");
        rest = after;
    }
    assert_eq!(rest, "");
}

#[tokio::test]
async fn a_long_file_goes_on_from_where_it_stopped_and_a_large_folder_goes_by_level() {
    let long: String = (1..=2_000).map(|n| format!("line \"{n}\"\n")).collect();
    let names: Vec<String> = (0..=WHOLE).map(|n| format!("lib/f{n}.js")).collect();
    let mut files: Vec<(&str, &str)> = names.iter().map(|name| (name.as_str(), "x\n")).collect();
    files.push(("long.txt", &long));
    let trial = host(&files);
    let text = trial.text(json!({ "repo": "portal", "path": "long.txt" })).await;
    assert!(text.ends_with(&format!(
        "[lines 1 to {LINES_MAX} of 2000; go on with from {}]\n",
        LINES_MAX + 1
    )));
    let next = json!({ "repo": "portal", "path": "long.txt", "from": 1_990 });
    assert!(trial.text(next).await.ends_with("2000\tline \"2000\"\n"));
    let top = trial.text(json!({ "repo": "portal" })).await;
    assert!(top.ends_with("which you can list next]\nlib/\nlong.txt\n"), "{top}");
}

#[tokio::test]
async fn an_answer_fits_what_the_sandbox_takes() {
    let wide = format!("{}\n", "\"\\\u{1}".repeat(200)).repeat(1_000);
    let trial = host(&[("wide.txt", &wide)]);
    for look in [
        json!({ "repo": "portal", "path": "wide.txt" }),
        json!({ "repo": "portal", "search": "\\\\" }),
    ] {
        let text = trial.text(look).await;
        assert!(Value::from(text.as_str()).to_string().len() < crate::wire::MAX_ANSWER);
    }
}

#[tokio::test]
async fn the_copy_is_fetched_anew_and_an_old_one_says_so() {
    let trial = portal();
    let readme = json!({ "repo": "portal", "path": "README.md" });
    assert!(trial.text(readme.clone()).await.contains("# Portal"));
    std::fs::write(trial.portal.path().join("README.md"), "# New\n").unwrap();
    commit_all(trial.portal.path());
    assert!(trial.text(readme.clone()).await.contains("# Portal"), "still new enough");
    trial.forget();
    let new = trial.text(readme.clone()).await;
    assert!(new.contains("# New") && !new.contains("it can be old"), "{new}");
    let before = trial.copies();
    trial.forget();
    trial.text(readme.clone()).await;
    assert_eq!(trial.copies(), before, "the same commit is not fetched twice");
    std::fs::write(trial.portal.path().join("README.md"), "# New again\n").unwrap();
    commit_all(trial.portal.path());
    trial.forget();
    assert!(trial.text(readme.clone()).await.contains("# New again"));
    assert_eq!(trial.copies().len(), 2, "an older copy goes");

    std::fs::rename(trial.portal.path().join(".git"), trial.portal.path().join("gone")).unwrap();
    trial.forget();
    let old = trial.text(readme.clone()).await;
    assert!(old.contains("# New") && old.contains("it can be old"), "{old}");
}

#[tokio::test]
async fn a_repository_that_does_not_come_says_so_and_one_that_left_is_removed() {
    let trial = portal();
    let left = trial.kept.path().join("code/0123456789abcdef.0123");
    std::fs::create_dir_all(&left).unwrap();
    // A host that stopped while it fetched leaves a part of a copy, which counts for nothing.
    let repo = trial.state.repo();
    let source = &sources(&repo.host, &repo.connectors)["portal"];
    let part = trial.kept.path().join("code").join(format!("{}.part", folder("portal", source)));
    std::fs::create_dir_all(&part).unwrap();
    std::fs::write(part.join("shallow.lock"), "").unwrap();
    trial.text(json!({ "repo": "portal" })).await;
    assert!(!left.exists() && !part.exists());

    let trial = portal();
    std::fs::rename(trial.portal.path().join(".git"), trial.portal.path().join("gone")).unwrap();
    let why = trial.look(json!({ "repo": "portal" })).await.unwrap_err();
    assert_eq!(why, "The host could not fetch portal; its log says why");
    // The next call does not try at once again.
    std::fs::rename(trial.portal.path().join("gone"), trial.portal.path().join(".git")).unwrap();
    assert!(trial.look(json!({ "repo": "portal" })).await.is_err());
    trial.forget();
    assert!(trial.look(json!({ "repo": "portal" })).await.is_ok());
}

#[test]
fn a_repository_of_the_board_comes_with_the_boards_token() {
    let connectors = json!({ "board": { "type": "board",
        "hosts": { "git": { "kind": "gitea", "url": "https://git.example.com/",
                            "token": { "secret": "board-gitea" } },
                   "github": { "kind": "github", "token": { "secret": "board-github" } },
                   "ghe": { "kind": "github", "url": "https://ghe.example.com/api/v3",
                            "token": { "secret": "board-ghe" } } },
        "repos": { "git/acme/portal": { "board": "x" }, "github/acme/app": { "board": "x" },
                   "ghe/acme/app": { "board": "x" } } } });
    let connectors: BTreeMap<String, Connector> = serde_json::from_value(connectors).unwrap();
    let dir = tempfile::tempdir().unwrap();
    crate::config::tests::write_repo(dir.path());
    let host = Repo::load(dir.path()).unwrap().host;
    let all = sources(&host, &connectors);
    let of = |name: &str| (all[name].url.as_str(), all[name].token.as_str());
    assert_eq!(of("git/acme/portal"), ("https://git.example.com/acme/portal.git", "board-gitea"));
    assert_eq!(of("github/acme/app"), ("https://github.com/acme/app.git", "board-github"));
    assert_eq!(of("ghe/acme/app"), ("https://ghe.example.com/acme/app.git", "board-ghe"));
}

#[test]
fn a_bot_that_names_a_repository_the_host_lacks_is_refused() {
    let trial = portal();
    let at = trial.bots.path().join("bots/product/bot.json");
    let text = std::fs::read_to_string(&at).unwrap().replace("\"portal\"", "\"web\"");
    std::fs::write(&at, text).unwrap();
    let error = format!("{:#}", Repo::load(trial.bots.path()).unwrap_err());
    assert!(error.contains("reach.code names \"web\""), "{error}");
}
