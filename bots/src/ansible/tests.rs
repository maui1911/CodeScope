use super::*;

#[test]
fn only_a_plain_true_leaves_check_mode_on() {
    for (line, off) in [
        ("    check_mode: false", true),
        ("    check_mode: no", true),
        ("    check_mode: False  # for real", true),
        (r#"    check_mode: "{{ really }}""#, true),
        ("    check_mode:", true),
        ("- { name: x, command: date, check_mode: false }", true),
        (r#"  "check_mode": false,"#, true),
        ("  - command: date check_mode=no", true),
        ("    check_mode: true", false),
        ("    check_mode: yes", false),
        (r#"    check_mode: "True""#, false),
        ("    when: not ansible_check_mode", false),
        ("# check_mode is left alone here", false),
        ("    name: restart nginx", false),
    ] {
        assert_eq!(sets_check_mode_off(line), off, "{line}");
    }
}

#[test]
fn the_first_task_that_turns_check_mode_off_is_named_by_its_file_and_line() {
    let tree = tempfile::tempdir().unwrap();
    let tasks = tree.path().join("roles/web/tasks");
    std::fs::create_dir_all(&tasks).unwrap();
    std::fs::write(tree.path().join("site.yml"), "- hosts: web\n  roles: [web]\n").unwrap();
    std::fs::write(tasks.join("main.yml"), "- name: a\n  command: date\n").unwrap();
    std::fs::write(tasks.join("notes.txt"), "Set check_mode for real runs.\n").unwrap();
    assert_eq!(turns_check_mode_off(tree.path()).unwrap(), None);
    std::fs::write(tasks.join("reboot.tasks"), "- command: reboot\n  check_mode: no\n").unwrap();
    assert_eq!(
        turns_check_mode_off(tree.path()).unwrap().as_deref(),
        Some("roles/web/tasks/reboot.tasks:2"),
        "an included task file counts whatever its name"
    );
    std::fs::remove_file(tasks.join("reboot.tasks")).unwrap();

    std::fs::write(
        tasks.join("main.yml"),
        "- name: a\n  command: date\n- name: b\n  command: reboot\n  check_mode: false\n",
    )
    .unwrap();
    assert_eq!(
        turns_check_mode_off(tree.path()).unwrap().as_deref(),
        Some("roles/web/tasks/main.yml:5")
    );
}

/// A repository with a playbook, a fake `ansible-playbook` that prints what it would change from
/// a file standing in for the server, and the runner over them.
#[cfg(unix)]
struct Lab {
    dir: tempfile::TempDir,
    origin: Git,
    ansible: Ansible,
}

#[cfg(unix)]
impl Lab {
    fn new() -> Self {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let origin = Git::new(root.join("infra"));
        std::fs::create_dir_all(origin.dir()).unwrap();
        origin.run(&["init", "-q", "-b", "main"], None, &[]).unwrap();
        for (key, value) in [("user.name", "Owner"), ("user.email", "owner@example.com")] {
            origin.run(&["config", key, value], None, &[]).unwrap();
        }
        std::fs::write(root.join("server"), "worker_processes 2;\n").unwrap();
        let fake = root.join("ansible-playbook");
        let script = format!(
            "#!/bin/sh\necho \"$*\" >> '{calls}'\n\
             if echo \" $* \" | grep -q ' --check '; then mode=CHECK; else mode=APPLY; fi\n\
             echo \"$mode $(cat site.yml) from $(cat '{server}') key s3cret-key\"\n",
            calls = root.join("calls").display(),
            server = root.join("server").display(),
        );
        std::fs::write(&fake, script).unwrap();
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::create_dir_all(root.join("secrets")).unwrap();
        let lab = Lab {
            ansible: Ansible {
                clones: root.join("clones"),
                secrets: root.join("secrets"),
                known_hosts: root.join("known_hosts"),
                program: fake,
                redact: Arc::new(|text| text.replace("s3cret-key", "[secret]")),
                timeout: Duration::from_secs(30),
            },
            origin,
            dir,
        };
        lab.commit("- hosts: web-1\n");
        lab
    }

    fn commit(&self, playbook: &str) -> String {
        std::fs::write(self.origin.dir().join("site.yml"), playbook).unwrap();
        self.origin.run(&["add", "-A"], None, &[]).unwrap();
        self.origin.run(&["commit", "-q", "-m", "change"], None, &[]).unwrap();
        self.origin.head().unwrap()
    }

    fn body(&self) -> Value {
        json!({ "action": "infra.apply", "input": { "host": "web-1" },
                "argv": ["ansible-playbook", "site.yml", "--limit", "web-1"],
                "repo": { "name": "infra", "url": self.origin.dir().display().to_string(),
                          "branch": "main" },
                "check_first": true, "commits": { "bots": "c1" } })
    }

    fn calls(&self) -> Vec<String> {
        let calls = std::fs::read_to_string(self.dir.path().join("calls")).unwrap_or_default();
        calls.lines().map(str::to_string).collect()
    }

    async fn run(&self, kind: &str, body: Value) -> Ran {
        let started = Started {
            id: 1,
            case: 1,
            body,
            runner: "ansible".into(),
            kind: kind.into(),
        };
        self.ansible.run(started).await
    }

    /// The body of the run of the proposal `check` was the check of, as approved.
    fn approved(&self, check: &Ran) -> Value {
        let mut body = self.body();
        body["commits"]["infra"] = json!(check.pinned);
        let output = (self.ansible.redact)(&check.output);
        body["check"] = crate::runs::check_view(&output);
        body
    }
}

#[cfg(unix)]
#[tokio::test]
async fn an_approved_playbook_runs_at_the_commit_checked_and_only_while_the_check_holds() {
    let lab = Lab::new();
    let head = lab.origin.head().unwrap();
    let check = lab.run("check", lab.body()).await;
    assert_eq!((check.exit_code, check.pinned.as_deref()), (Some(0), Some(head.as_str())));
    assert!(check.output.starts_with("CHECK - hosts: web-1 from worker_processes 2;"));
    let known_hosts = lab.ansible.known_hosts.display();
    assert_eq!(
        lab.calls(),
        [format!(
            "site.yml --limit web-1 --diff --check --forks 1 --ssh-common-args \
             -o UserKnownHostsFile={known_hosts} -o StrictHostKeyChecking=yes -o BatchMode=yes"
        )]
    );

    let ran = lab.run("action", lab.approved(&check)).await;
    assert_eq!((ran.exit_code, ran.stale, ran.error.as_deref()), (Some(0), false, None));
    assert!(ran.output.starts_with("APPLY - hosts: web-1"), "{}", ran.output);
    let calls = lab.calls();
    assert_eq!(calls.len(), 3, "the check again, then the run: {calls:?}");

    // A run that changed its own tree leaves nothing for the next: the commit's files return.
    let tree = lab.ansible.clones.join("infra.trees").join(&head).join("site.yml");
    std::fs::write(&tree, "- hosts: all\n").unwrap();
    let again = lab.run("check", lab.body()).await;
    assert!(again.output.starts_with("CHECK - hosts: web-1"), "{}", again.output);
    lab.calls();
    assert!(calls[1].contains("--check") && !calls[2].contains("--check"), "{calls:?}");

    // The server changed since the check: the same commit now shows something else.
    std::fs::write(lab.dir.path().join("server"), "worker_processes 4;\n").unwrap();
    let differs = lab.run("action", lab.approved(&check)).await;
    assert!(differs.stale, "{differs:?}");
    let error = differs.error.clone().unwrap();
    assert!(error.contains("other changes than the check the owner approved"), "{error}");
    assert!(differs.output.contains("[secret]") && !differs.output.contains("s3cret-key"));
    assert_eq!(lab.calls().len(), 5, "the check ran, the playbook did not");

    // The branch moved on: nothing runs, not even the check.
    let check = lab.run("check", lab.body()).await;
    let moved = lab.commit("- hosts: web-2\n");
    let stale = lab.run("action", lab.approved(&check)).await;
    assert!(stale.stale, "{stale:?}");
    assert!(stale.error.unwrap().contains(&format!("to {moved} since the check")));
    assert_eq!(lab.calls().len(), 6);
}

#[cfg(unix)]
#[tokio::test]
async fn a_playbook_that_turns_check_mode_off_is_never_checked() {
    let lab = Lab::new();
    lab.commit("- hosts: web-1\n  tasks:\n    - command: reboot\n      check_mode: false\n");
    let check = lab.run("check", lab.body()).await;
    assert_eq!(check.exit_code, None);
    let error = check.error.unwrap();
    assert!(error.contains("site.yml:4 sets check_mode"), "{error}");
    assert!(lab.calls().is_empty(), "ansible-playbook never started");

    let mut body = lab.body();
    body["check_first"] = json!(false);
    let pinned = lab.run("check", body).await;
    assert_eq!(pinned.exit_code, Some(0), "pinning alone runs no playbook: {pinned:?}");
    assert!(lab.calls().is_empty());
}

/// With a real `ansible-playbook` (`CODESCOPE_BOTS_ANSIBLE=<path>`): a check, the same check
/// again before the run, then the run, on this machine over a local connection.
#[cfg(unix)]
#[tokio::test]
#[ignore = "needs ansible-playbook, named by CODESCOPE_BOTS_ANSIBLE"]
async fn a_real_playbook_checks_the_same_twice_and_then_applies() {
    let program = std::env::var("CODESCOPE_BOTS_ANSIBLE").expect("CODESCOPE_BOTS_ANSIBLE");
    let mut lab = Lab::new();
    lab.ansible.program = PathBuf::from(program);
    let target = lab.dir.path().join("nginx.conf");
    std::fs::write(&target, "worker_processes 2;\n").unwrap();
    lab.commit(
        "- hosts: localhost\n  connection: local\n  gather_facts: false\n  tasks:\n\
         \x20   - name: nginx workers\n      ansible.builtin.copy:\n\
         \x20       dest: \"{{ target }}\"\n        content: \"worker_processes 4;\\n\"\n",
    );
    let mut body = lab.body();
    let words = ["ansible-playbook", "site.yml", "--limit", "localhost", "-e"];
    let mut argv: Vec<Value> = words.iter().map(|w| json!(w)).collect();
    argv.push(json!(format!("target={}", target.display())));
    body["argv"] = json!(argv);

    let check = lab.run("check", body.clone()).await;
    assert_eq!(check.exit_code, Some(0), "{}", check.output);
    assert!(check.output.contains("+worker_processes 4;"), "{}", check.output);
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "worker_processes 2;\n");

    body["commits"]["infra"] = json!(check.pinned);
    body["check"] = crate::runs::check_view(&(lab.ansible.redact)(&check.output));
    let ran = lab.run("action", body).await;
    assert!(!ran.stale && ran.exit_code == Some(0), "{ran:?}");
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "worker_processes 4;\n");
}
