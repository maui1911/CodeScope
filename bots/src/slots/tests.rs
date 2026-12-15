use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::os::unix::net::UnixStream;

use super::inside::{Ways, one_job};
use super::*;

struct Side {
    dir: tempfile::TempDir,
    slots: Slots,
    stop: tokio::sync::watch::Sender<bool>,
}

impl Side {
    fn new() -> Self {
        Self::on(tempfile::tempdir().unwrap())
    }

    fn on(dir: tempfile::TempDir) -> Self {
        let (stop, stopping) = tokio::sync::watch::channel(false);
        let slots = Slots::start(&dir.path().join("slots"), dir.path(), stopping).unwrap();
        Side { dir, slots, stop }
    }

    /// Sandbox `number`'s root process for one life, which ends with its job.
    fn container(&self, number: u32) -> std::thread::JoinHandle<bool> {
        let socket = self.dir.path().join(format!("slots/{number}/job/job.sock"));
        let ways =
            Ways { before: vec![], user: None, folder: "/", sweep: || {}, leave: || {} };
        std::thread::spawn(move || {
            one_job(UnixStream::connect(socket).unwrap(), &ways).unwrap_or(false)
        })
    }

    fn wake(&self, wake: i64, case: i64) -> Prepared {
        let at = |name: &str| {
            let dir = self.dir.path().join(name);
            std::fs::create_dir_all(&dir).unwrap();
            dir
        };
        let dir = at(&format!("wakes/w_{wake}"));
        std::fs::write(dir.join("instructions.md"), "watch").unwrap();
        let home = at(&format!("wakes/w_{wake}/bot"));
        std::fs::write(home.join("SOUL.md"), "calm").unwrap();
        Prepared {
            wake,
            case,
            bot: "sentinel".into(),
            dir,
            home,
            work: at(&format!("work/c_{case}")),
            agent: at(&format!("agents/c_{case}")),
        }
    }

    fn has(&self, path: &str) -> bool {
        self.dir.path().join(path).exists()
    }

    async fn seat(&self, case: i64) -> Box<dyn Seat> {
        let slots = self.slots.clone();
        let seat = tokio::task::spawn_blocking(move || slots.seat(case));
        tokio::time::timeout(Duration::from_secs(10), seat).await.unwrap().unwrap().unwrap()
    }

    async fn until(&self, what: impl Fn(&State) -> bool) {
        for _ in 0..1_000 {
            if what(&self.slots.0.lock()) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("it never came to that");
    }
}

fn sh(script: &str) -> Invocation {
    Invocation {
        program: "sh".into(),
        args: vec!["-c".into(), script.into()],
        env: vec![("TOKEN".into(), "t0ken".into())],
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_wake_runs_on_its_own_files_and_they_go_home_after_it() {
    let side = Side::new();
    assert!(!side.slots.has_room());
    let container = side.container(2);
    side.until(|state| state.slots[&2].is_free()).await;
    let seat = side.seat(3).await;
    assert!(!side.slots.has_room(), "taken before it is filled");
    let wake = side.wake(7, 3);
    std::fs::write(wake.agent.join("transcript"), "hi").unwrap();
    let placed = seat.fill(wake).unwrap();
    assert_eq!(placed.work, side.dir.path().join("slots/2/work"));
    assert!(side.has("slots/2/bot/SOUL.md") && side.has("slots/2/wake/instructions.md"));
    assert!(side.has("slots/2/agent/transcript") && !side.has("agents/c_3/transcript"));
    let note = placed.work.join("n");
    let script = format!(
        "echo $TOKEN $HOME $HTTPS_PROXY; echo note > {}; echo oops >&2; exit 3",
        note.display()
    );
    let mut agent = side.slots.launch(&placed, &sh(&script)).unwrap();
    assert_eq!(agent.line().await.unwrap(), "t0ken /tmp http://127.0.0.1:8080");
    assert_eq!(agent.line().await, None);
    assert_eq!(agent.exit().await, Exit { code: Some(3), stderr: "oops".into() });
    side.slots.ended(&placed);
    assert!(note.exists(), "they stay until the host is done with them");
    drop(seat);
    assert!(side.has("work/c_3/n") && side.has("agents/c_3/transcript"));
    for name in MOUNTS {
        let left = std::fs::read_dir(side.dir.path().join("slots/2").join(name)).unwrap();
        assert_eq!(left.count(), 0, "{name}");
    }
    assert!(!side.has("slots/2/job/held.json"));
    assert!(container.join().unwrap(), "its life ends with the job");
    assert!(!side.slots.has_room(), "and it takes no other");
    side.container(2);
    side.until(|state| state.slots[&2].is_free()).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_agent_hears_its_signals() {
    let side = Side::new();
    side.container(1);
    let seat = side.seat(1).await;
    let placed = seat.fill(side.wake(1, 1)).unwrap();
    let script = "trap 'echo stopped; exit 4' INT; echo on; while :; do sleep 0.05; done";
    let mut agent = side.slots.launch(&placed, &sh(script)).unwrap();
    assert_eq!(agent.line().await.unwrap(), "on");
    agent.stop(Stop::Interrupt);
    assert_eq!(agent.line().await.unwrap(), "stopped");
    assert_eq!(agent.exit().await.code, Some(4));
}

#[tokio::test(flavor = "multi_thread")]
async fn files_a_lost_sandbox_holds_wait_for_its_next_life() {
    let side = Side::new();
    // A container that goes away in the middle of its job.
    let socket = side.dir.path().join("slots/1/job/job.sock");
    let mut dying = UnixStream::connect(socket).unwrap();
    Frame::Hello(crate::VERSION.into()).write(&mut dying).unwrap();
    let seat = side.seat(5).await;
    let placed = seat.fill(side.wake(1, 5)).unwrap();
    let agent = side.slots.launch(&placed, &sh("true")).unwrap();
    assert!(matches!(Frame::read(&mut dying).unwrap(), Some(Frame::Job(_))));
    std::fs::write(placed.work.join("n"), "half").unwrap();
    drop(dying);
    let exit = agent.exit().await;
    assert!(exit.code.is_none() && exit.stderr.contains("went away"), "{exit:?}");
    drop(seat);
    assert!(!side.has("work/c_5/n"), "something may still write there");
    // Another case may go on elsewhere meanwhile; the same one may not.
    side.container(2);
    side.until(|state| state.slots[&2].is_free()).await;
    let slots = side.slots.clone();
    let same = tokio::task::spawn_blocking(move || slots.seat(5));
    drop(side.seat(6).await);
    assert!(!same.is_finished());
    side.container(1);
    drop(same.await.unwrap().unwrap());
    assert!(side.has("work/c_5/n"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_host_that_starts_again_brings_home_what_its_sandboxes_held() {
    let side = Side::new();
    side.container(1);
    let seat = side.seat(9).await;
    let placed = seat.fill(side.wake(1, 9)).unwrap();
    std::fs::write(placed.work.join("n"), "half").unwrap();
    let Side { dir, slots, stop } = side;
    stop.send(true).unwrap();
    // A host that is killed puts nothing away.
    slots.0.lock().slots.get_mut(&1).unwrap().open = true;
    drop((seat, slots));
    assert!(dir.path().join("slots/1/job/held.json").exists());
    let side = Side::on(dir);
    assert!(!side.slots.has_room());
    side.container(1);
    side.until(|state| state.slots[&1].is_free()).await;
    assert!(side.has("work/c_9/n"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_sandbox_of_another_build_takes_no_job() {
    let side = Side::new();
    let socket = side.dir.path().join("slots/1/job/job.sock");
    let mut other = UnixStream::connect(socket).unwrap();
    Frame::Hello("codescope-bots 0.0.0 (build other)".into()).write(&mut other).unwrap();
    assert_eq!(Frame::read(&mut other).unwrap(), None);
    let slots = side.slots.clone();
    let why = tokio::task::spawn_blocking(move || slots.check()).await.unwrap().unwrap_err();
    assert!(why.to_string().contains("sandbox 1 is codescope-bots 0.0.0"), "{why}");
    side.container(2);
    side.until(|state| state.slots[&2].is_free()).await;
    side.slots.check().unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn an_attached_session_gets_a_terminal_until_the_host_ends_it() {
    let side = Side::new();
    side.container(1);
    let seat = side.seat(1).await;
    let placed = seat.fill(side.wake(4, 1)).unwrap();
    let script = "test -t 0 && test -t 1 && echo tty; read -r said; echo \"said $said\"; \
                  while ! stty size | grep -q '40 120'; do sleep 0.05; done; echo sized; sleep 60";
    let join = side.slots.start_attached(&placed, &sh(script)).unwrap();
    assert_eq!(join[..2], [sandbox::BINARY.to_string(), "terminal".into()]);
    let mode = std::fs::metadata(&join[2]).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    let mut owner = UnixStream::connect(&join[2]).unwrap();
    Frame::Input(b"hello\r".to_vec()).write(&mut owner).unwrap();
    Frame::Size(40, 120).write(&mut owner).unwrap();
    let mut seen = String::new();
    while !seen.contains("sized") {
        let Some(Frame::Out(bytes)) = Frame::read(&mut owner).unwrap() else { panic!("{seen}") };
        seen.push_str(&String::from_utf8_lossy(&bytes));
    }
    assert!(seen.contains("tty") && seen.contains("said hello"), "{seen}");
    let (slots, of) = (side.slots.clone(), placed.clone());
    let ended = tokio::task::spawn_blocking(move || slots.wait_attached(&of));
    assert!(!ended.is_finished());
    side.slots.ended(&placed);
    ended.await.unwrap();
    assert!(!side.slots.0.lock().slots[&1].open, "nothing of it runs any more");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_session_ends_when_its_agent_reads_nothing_and_its_owner_hangs() {
    let side = Side::new();
    let container = side.container(1);
    let seat = side.seat(1).await;
    let placed = seat.fill(side.wake(4, 1)).unwrap();
    let script = "stty raw -echo; echo on; while :; do echo xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx; done";
    let join = side.slots.start_attached(&placed, &sh(script)).unwrap();
    let mut owner = UnixStream::connect(&join[2]).unwrap();
    assert!(matches!(Frame::read(&mut owner).unwrap(), Some(Frame::Out(_))));
    // More than a terminal holds, and from here on the owner reads nothing either.
    for _ in 0..16 {
        Frame::Input(vec![b'x'; 4_096]).write(&mut owner).unwrap();
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    let slots = side.slots.clone();
    tokio::task::spawn_blocking(move || {
        slots.ended(&placed);
        drop(seat);
    })
    .await
    .unwrap();
    side.until(|state| state.slots[&1].since.is_some() || !state.slots[&1].open).await;
    for _ in 0..1_000 {
        if container.is_finished() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the sandbox still runs");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_folder_the_agent_closed_is_open_for_the_next_wake() {
    let side = Side::new();
    side.container(1);
    let seat = side.seat(1).await;
    let placed = seat.fill(side.wake(1, 1)).unwrap();
    let mode = |mode| std::fs::Permissions::from_mode(mode);
    std::fs::write(placed.work.join("n"), "x").unwrap();
    std::fs::set_permissions(&placed.work, mode(0o000)).unwrap();
    std::fs::set_permissions(&placed.agent, mode(0o777)).unwrap();
    drop(seat);
    assert!(side.has("work/c_1/n"));
    for folder in [&placed.work, &placed.agent] {
        assert_eq!(std::fs::metadata(folder).unwrap().permissions().mode() & 0o7777, 0o700);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_host_killed_while_it_wrote_its_record_starts_again() {
    let dir = tempfile::tempdir().unwrap();
    make_folders(&dir.path().join("slots")).unwrap();
    std::fs::write(dir.path().join("slots/1/job/held.new"), "{\"case\":").unwrap();
    let side = Side::on(dir);
    side.container(1);
    side.until(|state| state.slots[&1].is_free()).await;
    drop(side.seat(1).await.fill(side.wake(1, 1)).unwrap());
}

#[tokio::test]
async fn output_comes_by_line_and_a_line_too_long_is_left_out() {
    let mut said = b"one\n".to_vec();
    said.extend(std::iter::repeat_n(b'x', MAX_LINE + 10));
    said.extend(b"\nlast");
    let (to, mut lines) = mpsc::channel(4);
    read_lines(&said[..], to).await;
    assert_eq!(lines.recv().await.unwrap(), "one");
    assert_eq!(lines.recv().await.unwrap(), "last");
    assert_eq!(lines.recv().await, None);
}

#[test]
fn files_move_and_go_without_following_a_link() {
    let dir = tempfile::tempdir().unwrap();
    let at = |name: &str| dir.path().join(name);
    for name in ["from/sub", "to", "outside"] {
        std::fs::create_dir_all(at(name)).unwrap();
    }
    std::fs::write(at("outside/kept"), "x").unwrap();
    symlink(at("outside"), at("from/link")).unwrap();
    move_all(&at("from"), &at("to")).unwrap();
    assert!(std::fs::symlink_metadata(at("to/link")).unwrap().is_symlink());
    clear(&at("to")).unwrap();
    assert_eq!(std::fs::read_dir(at("to")).unwrap().count(), 0);
    assert!(at("outside/kept").exists());
}

#[test]
fn a_root_host_hands_the_wake_over_without_following_links() {
    let dir = tempfile::tempdir().unwrap();
    let at = |name: &str| dir.path().join(name);
    for name in ["wake", "bot", "work", "agent"] {
        std::fs::create_dir_all(at(name)).unwrap();
    }
    let outside = at("outside");
    std::fs::write(&outside, "x").unwrap();
    let before = std::fs::metadata(&outside).unwrap().uid();
    symlink(&outside, at("wake/link")).unwrap();
    std::fs::write(at("bot/SOUL.md"), "x").unwrap();
    let wake = Prepared {
        wake: 1,
        case: 1,
        bot: "sentinel".into(),
        dir: at("wake"),
        home: at("bot"),
        work: at("work"),
        agent: at("agent"),
    };
    hand_over(&wake).unwrap();
    let root = nix::unistd::geteuid().is_root();
    let want = if root { SANDBOX_USER.0 } else { before };
    for name in ["wake", "bot", "bot/SOUL.md", "work", "agent"] {
        assert_eq!(std::fs::metadata(at(name)).unwrap().uid(), want, "{name}");
    }
    assert_eq!(std::fs::metadata(&outside).unwrap().uid(), before);
}

#[test]
fn the_image_pins_what_the_host_is_built_for() {
    use crate::claude;
    let dockerfile = include_str!("../../image/Dockerfile").replace('\r', "");
    let (others, sandbox) = dockerfile.split_once(" AS sandbox\n").unwrap();
    assert!(sandbox.contains(&format!("@anthropic-ai/claude-code@{} ", claude::VERSION)));
    assert!(sandbox.contains(&format!("--uid {} ", SANDBOX_USER.0)));
    assert!(sandbox.contains(&format!("/codescope-bots {}\n", crate::sandbox::BINARY)));
    assert!(!sandbox.contains(" git"));
    assert!(!others.contains("claude-code"), "the host's image is ours to hand out");
    let settings: serde_json::Value =
        serde_json::from_str(include_str!("../../image/managed-settings.json")).unwrap();
    assert_eq!(settings["allowManagedHooksOnly"], true);
    let hooks = settings["hooks"]["PreToolUse"].as_array().unwrap();
    assert_eq!(hooks.len(), 1);
    assert_eq!(hooks[0]["matcher"], "*");
    let hook = &hooks[0]["hooks"][0];
    assert_eq!(hook["command"], crate::sandbox::BINARY);
    assert_eq!(hook["args"], serde_json::json!(["hook", "pre-tool-use"]));
    assert_eq!(hook["onFailure"], "block");
    assert!(hook["timeout"].as_u64().unwrap() * 1000 > crate::hook::DEADLINE.as_millis() as u64);
    let ssh = include_str!("../../image/ssh_config");
    assert!(ssh.contains(&format!("ProxyCommand {} connect %h %p", crate::sandbox::BINARY)));
    assert!(ssh.contains("StrictHostKeyChecking yes"));
}

#[test]
fn the_version_names_the_sources_it_was_built_from() {
    let prefix = concat!("codescope-bots ", env!("CARGO_PKG_VERSION"), " (build ");
    let build = crate::VERSION
        .strip_prefix(prefix)
        .and_then(|rest| rest.strip_suffix(')'))
        .unwrap();
    assert_eq!(build.len(), 12);
    assert!(build.bytes().all(|b| b.is_ascii_hexdigit()), "{build}");
}
