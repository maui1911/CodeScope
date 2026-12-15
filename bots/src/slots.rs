//! The sandboxes a wake runs in: containers without a network that stand ready next to the host
//! and share one folder with it each. The host starts none itself, so it needs no say over the
//! machine's Docker. A sandbox connects to its socket, takes one job and ends; Docker starts it
//! again, empty. See `security.md` §5.

pub mod frames;
pub mod inside;
pub mod terminal;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use tokio::io::{
    AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWriteExt, BufReader,
};
use tokio::sync::{mpsc, oneshot};

use crate::claude::Invocation;
use crate::runner::{Agent, Exit, Launcher, MAX_LINE, Prepared, Seat, Stop};
use crate::sandbox::{self, SANDBOX_USER};
use frames::{Frame, Job};

/// How many sandboxes a host has folders for; the owner starts as many as they like of them.
pub const MOST: u32 = 8;

/// The folders of one sandbox that it mounts as `/bot`, `/wake`, `/work` and `/agent`.
const MOUNTS: [&str; 4] = ["bot", "wake", "work", "agent"];
/// The folder its root process mounts as `/job`, closed to the agent.
const JOB: &str = "job";
const SOCKET: &str = "job.sock";
const HELD: &str = "held.json";

/// Where a sandbox finds its host.
pub const HOST: &str = "/job/job.sock";

/// How long a sandbox that went away with a wake's files has to come back empty.
const GONE: Duration = Duration::from_secs(60);
const HELLO: Duration = Duration::from_secs(10);
const ENDING: Duration = Duration::from_secs(5);
const STDERR_KEPT: usize = 4_096;
const FIRST: Duration = Duration::from_secs(20);
const JOINING: Duration = Duration::from_secs(30);

/// Makes the folders the sandboxes mount, for the containers to start on.
pub fn make_folders(slots: &Path) -> Result<()> {
    for number in 1..=MOST {
        for name in MOUNTS.into_iter().chain([JOB]) {
            let dir = slots.join(number.to_string()).join(name);
            std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
            close(&dir)?;
        }
    }
    Ok(())
}

/// Gives a folder to its owner alone.
fn close(dir: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
        .with_context(|| format!("setting the permissions of {}", dir.display()))
}

/// Whose files a sandbox holds, and where they go when it is done.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Held {
    case: i64,
    work: PathBuf,
    agent: PathBuf,
}

/// What the host sends a sandbox that stands ready.
struct Order {
    job: Job,
    input: mpsc::UnboundedReceiver<Frame>,
    output: mpsc::Sender<Frame>,
}

#[derive(Default)]
struct Slot {
    /// Takes a job, while its sandbox stands ready.
    idle: Option<oneshot::Sender<Order>>,
    /// The wake and the case it is taken for.
    taken: Option<(Option<i64>, i64)>,
    /// What lies in its folders.
    held: Option<Held>,
    /// Whether its sandbox may still touch them: from a job's start until it says nothing runs.
    open: bool,
    /// Since when its sandbox is away with them.
    since: Option<Instant>,
    /// Reaches the job that runs; the sandbox stops once nobody can any more.
    input: Option<mpsc::UnboundedSender<Frame>>,
}

impl Slot {
    fn is_free(&self) -> bool {
        self.idle.is_some() && self.taken.is_none() && self.held.is_none()
    }

    fn runs(&self) -> bool {
        self.open && self.since.is_none()
    }
}

struct Shared {
    slots: PathBuf,
    terminals: PathBuf,
    state: Mutex<State>,
    changed: Condvar,
}

#[derive(Default)]
struct State {
    slots: BTreeMap<u32, Slot>,
    stopping: bool,
    refused: Option<String>,
}

/// Runs each wake in a sandbox that stands ready.
#[derive(Clone)]
pub struct Slots(Arc<Shared>);

impl Slots {
    /// Listens for the sandboxes whose folders are under `slots`; `terminals` takes the sockets
    /// the owner's attached sessions are joined on.
    pub fn start(
        slots: &Path,
        terminals: &Path,
        stopping: tokio::sync::watch::Receiver<bool>,
    ) -> Result<Self> {
        make_folders(slots)?;
        let mut state = State::default();
        let mut listeners = Vec::new();
        for number in 1..=MOST {
            let job = slots.join(number.to_string()).join(JOB);
            let held = match std::fs::read(job.join(HELD)) {
                Ok(held) => Some(serde_json::from_slice(&held).context("reading held.json")?),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
                Err(error) => return Err(error).context("reading held.json"),
            };
            let since = held.as_ref().map(|_| Instant::now());
            state.slots.insert(number, Slot { held, since, ..Slot::default() });
            listeners.push((number, listen(&job.join(SOCKET))?));
        }
        let shared = Arc::new(Shared {
            slots: slots.to_path_buf(),
            terminals: terminals.to_path_buf(),
            state: Mutex::new(state),
            changed: Condvar::new(),
        });
        for (number, listener) in listeners {
            let (shared, mut stopping) = (shared.clone(), stopping.clone());
            tokio::spawn(async move {
                tokio::select! {
                    () = shared.clone().serve(number, listener) => {}
                    _ = stopping.wait_for(|stop| *stop) => {}
                }
                shared.lock().stopping = true;
                shared.changed.notify_all();
            });
        }
        Ok(Slots(shared))
    }

    fn order(&self, wake: &Prepared, job: Job) -> Result<Running> {
        let mut state = self.0.lock();
        let slot = state.of(wake.wake).context("the wake has no sandbox")?;
        let idle = slot.idle.take().context("the wake's sandbox went away; it starts again")?;
        let (input, input_of) = mpsc::unbounded_channel();
        let (output_to, output) = mpsc::channel(64);
        slot.open = true;
        slot.input = Some(input.clone());
        if idle.send(Order { job, input: input_of, output: output_to }).is_err() {
            (slot.open, slot.input) = (false, None);
            bail!("the wake's sandbox went away; it starts again");
        }
        Ok(Running { input, output })
    }
}

struct Running {
    input: mpsc::UnboundedSender<Frame>,
    output: mpsc::Receiver<Frame>,
}

impl State {
    fn of(&mut self, wake: i64) -> Option<&mut Slot> {
        self.slots
            .values_mut()
            .find(|slot| slot.taken.is_some_and(|(of, _)| of == Some(wake)))
    }
}

fn listen(socket: &Path) -> Result<tokio::net::UnixListener> {
    use std::os::unix::fs::PermissionsExt;
    match std::fs::remove_file(socket) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
            return Err(error).with_context(|| format!("removing {}", socket.display()));
        }
        _ => {}
    }
    let listener = tokio::net::UnixListener::bind(socket)
        .with_context(|| format!("listening on {}", socket.display()))?;
    std::fs::set_permissions(socket, std::fs::Permissions::from_mode(0o600))?;
    Ok(listener)
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Waits for a change, or a moment, as some of what is waited for is the time.
    fn wait<'a>(&self, state: MutexGuard<'a, State>) -> MutexGuard<'a, State> {
        let waited = self.changed.wait_timeout(state, Duration::from_millis(250));
        waited.unwrap_or_else(PoisonError::into_inner).0
    }

    /// Takes the sandbox's connections one after another: only its root process reaches the
    /// socket, and a container makes one that counts, so a new one is a new, empty container.
    async fn serve(self: Arc<Self>, number: u32, listener: tokio::net::UnixListener) {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                tokio::time::sleep(Duration::from_secs(1)).await;
                continue;
            };
            if let Err(error) = self.clone().one(number, stream).await {
                eprintln!("codescope-bots: sandbox {number}: {error:#}");
                tokio::time::sleep(Duration::from_secs(5)).await;
            }
        }
    }

    async fn one(self: Arc<Self>, number: u32, stream: tokio::net::UnixStream) -> Result<()> {
        let (mut from, mut to) = stream.into_split();
        match tokio::time::timeout(HELLO, Frame::next(&mut from)).await {
            Ok(Ok(Some(Frame::Hello(build)))) if build == crate::VERSION => {}
            Ok(Ok(Some(Frame::Hello(build)))) => {
                let why = format!(
                    "sandbox {number} is {build} and this host {}: build both from one commit",
                    crate::VERSION
                );
                let known = self.lock().refused.replace(why.clone());
                self.changed.notify_all();
                if known.as_ref() != Some(&why) {
                    eprintln!("codescope-bots: {why}");
                }
                return Ok(());
            }
            _ => return Ok(()),
        }
        // What an earlier wake left in the folders goes home before anyone else gets them.
        while self.lock().slots.get(&number).is_some_and(|slot| slot.taken.is_some()) {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let (ready, order) = oneshot::channel();
        {
            let mut state = self.lock();
            let slot = state.slots.entry(number).or_default();
            slot.open = false;
            self.empty(number, slot)?;
            slot.idle = Some(ready);
            state.refused = None;
        }
        self.changed.notify_all();
        let mut gone = [0u8; 1];
        let order = tokio::select! {
            biased;
            order = order => order,
            // A sandbox says nothing before it has a job.
            _ = from.read(&mut gone) => {
                if let Some(slot) = self.lock().slots.get_mut(&number) {
                    slot.idle = None;
                }
                self.changed.notify_all();
                return Ok(());
            }
        };
        let Ok(Order { job, mut input, output }) = order else {
            return Ok(());
        };
        let over = async {
            while let Ok(Some(frame)) = Frame::next(&mut from).await {
                let ended = matches!(frame, Frame::Exit(_));
                if ended {
                    self.settled(number, false);
                }
                let _ = output.send(frame).await;
                if ended {
                    return;
                }
            }
        };
        let orders = async {
            to.write_all(&Frame::Job(job).bytes()?).await?;
            // Without anyone to hear it, the wake is over: the connection closes.
            while let Some(frame) = input.recv().await {
                to.write_all(&frame.bytes()?).await?;
            }
            anyhow::Ok(())
        };
        tokio::select! {
            () = over => {}
            _ = orders => {}
        }
        self.settled(number, true);
        Ok(())
    }

    /// A job is over: nothing of it runs any more, or, when its sandbox is `away`, nobody knows.
    fn settled(&self, number: u32, away: bool) {
        if let Some(slot) = self.lock().slots.get_mut(&number) {
            (slot.idle, slot.input) = (None, None);
            match away {
                true if slot.open => slot.since = Some(Instant::now()),
                true => {}
                false => slot.open = false,
            }
        }
        self.changed.notify_all();
    }

    fn folder(&self, number: u32, name: &str) -> PathBuf {
        self.slots.join(number.to_string()).join(name)
    }

    /// Moves what the slot holds back where it belongs and clears the rest of its folders.
    fn empty(&self, number: u32, slot: &mut Slot) -> Result<()> {
        // The agent had two of them as its own, and may have closed them.
        for name in MOUNTS {
            close(&self.folder(number, name))?;
        }
        if let Some(held) = &slot.held {
            for (name, home) in [("work", &held.work), ("agent", &held.agent)] {
                std::fs::create_dir_all(home)?;
                move_all(&self.folder(number, name), home)?;
            }
        }
        for name in MOUNTS {
            clear(&self.folder(number, name))?;
        }
        match std::fs::remove_file(self.folder(number, JOB).join(HELD)) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error.into()),
            _ => {}
        }
        slot.held = None;
        slot.since = None;
        Ok(())
    }

    /// Writes down whose files the slot gets, whole or not at all, as a host that starts reads it.
    fn record(&self, number: u32, held: &Held) -> Result<()> {
        let record = self.folder(number, JOB).join(HELD);
        let new = record.with_extension("new");
        let mut file = std::fs::File::create(&new)?;
        std::io::Write::write_all(&mut file, &serde_json::to_vec(held)?)?;
        file.sync_all()?;
        std::fs::rename(&new, &record)?;
        Ok(())
    }

    fn fill(&self, number: u32, mut wake: Prepared) -> Result<Prepared> {
        let held = Held {
            case: wake.case,
            work: wake.work.clone(),
            agent: wake.agent.clone(),
        };
        let mut state = self.lock();
        let slot = state.slots.get_mut(&number).context("the sandbox is gone")?;
        self.empty(number, slot)?;
        self.record(number, &held)?;
        slot.held = Some(held);
        slot.taken = Some((Some(wake.wake), wake.case));
        for (name, place) in [
            // First: the bot's folder is made inside the wake's.
            ("bot", &mut wake.home),
            ("wake", &mut wake.dir),
            ("work", &mut wake.work),
            ("agent", &mut wake.agent),
        ] {
            let mounted = self.folder(number, name);
            move_all(place, &mounted)?;
            if name == "bot" {
                let _ = std::fs::remove_dir(&*place);
            }
            *place = mounted;
        }
        Ok(wake)
    }
}

/// Moves everything in `from` into `to`, on the same filesystem, following no link.
fn move_all(from: &Path, to: &Path) -> Result<()> {
    for entry in std::fs::read_dir(from).with_context(|| format!("reading {}", from.display()))? {
        let entry = entry?;
        std::fs::rename(entry.path(), to.join(entry.file_name())).with_context(|| {
            format!("moving {} to {}", entry.path().display(), to.display())
        })?;
    }
    Ok(())
}

fn clear(dir: &Path) -> Result<()> {
    for entry in std::fs::read_dir(dir).with_context(|| format!("reading {}", dir.display()))? {
        let entry = entry?;
        match entry.file_type()?.is_dir() {
            true => std::fs::remove_dir_all(entry.path()),
            false => std::fs::remove_file(entry.path()),
        }
        .with_context(|| format!("removing {}", entry.path().display()))?;
    }
    Ok(())
}

/// A sandbox taken for one wake. When it goes, the wake's files go home: at once when nothing
/// runs in the sandbox any more, else when the sandbox is back.
struct Taken {
    shared: Arc<Shared>,
    number: u32,
}

impl Seat for Taken {
    fn fill(&self, wake: Prepared) -> Result<Prepared> {
        self.shared.fill(self.number, wake)
    }
}

impl Drop for Taken {
    fn drop(&mut self) {
        {
            let mut state = self.shared.lock();
            if let Some(slot) = state.slots.get_mut(&self.number) {
                (slot.taken, slot.input) = (None, None);
                let emptied = match slot.open {
                    false => self.shared.empty(self.number, slot),
                    true => Ok(()),
                };
                if slot.held.is_some() {
                    slot.since.get_or_insert_with(Instant::now);
                }
                if let Err(error) = emptied {
                    eprintln!("codescope-bots: sandbox {}: {error:#}", self.number);
                }
            }
        }
        self.shared.changed.notify_all();
    }
}

impl Launcher for Slots {
    /// Waits for the first sandbox of this build, for as long as a container takes to start.
    fn check(&self) -> Result<()> {
        let until = Instant::now() + FIRST;
        let mut state = self.0.lock();
        loop {
            if state.slots.values().any(|slot| slot.idle.is_some()) || state.stopping {
                return Ok(());
            }
            if let Some(why) = &state.refused {
                bail!("{why}");
            }
            if Instant::now() >= until {
                bail!("no sandbox has come up; `docker compose logs sandbox-1` says why.");
            }
            state = self.0.wait(state);
        }
    }

    fn has_room(&self) -> bool {
        self.0.lock().slots.values().any(Slot::is_free)
    }

    fn seat(&self, case: i64) -> Result<Box<dyn Seat>> {
        let mut state = self.0.lock();
        loop {
            if state.stopping {
                bail!("the host stops");
            }
            let mut away = false;
            for (number, slot) in &mut state.slots {
                let of_case = slot.held.as_ref().is_some_and(|held| held.case == case);
                if slot.taken.is_some() || !of_case {
                    continue;
                }
                if slot.since.is_some_and(|since| since.elapsed() < GONE) {
                    away = true;
                } else {
                    // Its container is gone for good, such as one the owner took away.
                    slot.open = false;
                    self.0.empty(*number, slot)?;
                }
            }
            let free = state.slots.iter_mut().find(|(_, slot)| slot.is_free());
            if !away && let Some((number, slot)) = free {
                slot.taken = Some((None, case));
                return Ok(Box::new(Taken { shared: self.0.clone(), number: *number }));
            }
            state = self.0.wait(state);
        }
    }

    fn launch(&self, wake: &Prepared, invocation: &Invocation) -> Result<Agent> {
        hand_over(wake)?;
        let Running { input, mut output } = self.order(wake, job(invocation, false))?;
        let (mut out_to, out) = tokio::io::duplex(64 * 1024);
        let (mut err_to, err) = tokio::io::duplex(64 * 1024);
        let (lines_to, lines) = mpsc::channel(64);
        let (exit_to, exit) = oneshot::channel();
        tokio::spawn(read_lines(out, lines_to));
        let tail = tokio::spawn(read_tail(err));
        tokio::spawn(async move {
            let mut ended = None;
            while let Some(frame) = output.recv().await {
                match frame {
                    Frame::Out(bytes) => drop(out_to.write_all(&bytes).await),
                    Frame::Err(bytes) => drop(err_to.write_all(&bytes).await),
                    Frame::Exit(code) => ended = Some(code),
                    _ => {}
                }
            }
            if ended.is_none() {
                let said = b"\nthe sandbox went away, such as for want of memory";
                let _ = err_to.write_all(said).await;
            }
            drop((out_to, err_to));
            let stderr = tail.await.unwrap_or_default();
            let _ = exit_to.send(Exit { code: ended.flatten(), stderr });
        });
        Ok(Agent::new(lines, exit, move |how| {
            let _ = input.send(Frame::Signal(how));
        }))
    }

    fn start_attached(&self, wake: &Prepared, invocation: &Invocation) -> Result<Vec<String>> {
        hand_over(wake)?;
        let socket = self.0.terminals.join(format!("terminal-{}.sock", wake.wake));
        let listener = listen(&socket)?;
        let running = self.order(wake, job(invocation, true))?;
        let path = socket.clone();
        tokio::spawn(async move {
            if let Err(error) = carry(listener, running).await {
                eprintln!("codescope-bots: an attached session's terminal: {error:#}");
            }
            let _ = std::fs::remove_file(&path);
        });
        let join = [sandbox::BINARY, "terminal", &socket.to_string_lossy()];
        Ok(join.map(String::from).into())
    }

    fn wait_attached(&self, wake: &Prepared) {
        let mut state = self.0.lock();
        while !state.stopping && state.of(wake.wake).is_some_and(|slot| slot.runs()) {
            state = self.0.wait(state);
        }
    }

    /// Stops what still runs of the wake, and gives its sandbox a moment to say so.
    fn ended(&self, wake: &Prepared) {
        let until = Instant::now() + ENDING;
        let mut state = self.0.lock();
        let mut told = false;
        while Instant::now() < until && !state.stopping {
            let Some(slot) = state.of(wake.wake) else { return };
            if !slot.runs() {
                return;
            }
            if let Some(input) = slot.input.as_ref().filter(|_| !told) {
                told = true;
                let _ = input.send(Frame::Signal(Stop::Kill));
            }
            state = self.0.wait(state);
        }
    }
}

/// Carries an attached session's terminal between the sandbox and the owner's `terminal`.
async fn carry(listener: tokio::net::UnixListener, running: Running) -> Result<()> {
    let Running { input, mut output } = running;
    // Held weakly: once the host is done with the session its sandbox goes, also when the owner's
    // terminal hangs and takes nothing any more.
    let input = {
        let held = input;
        held.downgrade()
    };
    let send = |frame| input.upgrade().is_some_and(|input| input.send(frame).is_ok());
    let Ok(joined) = tokio::time::timeout(JOINING, listener.accept()).await else {
        send(Frame::Signal(Stop::Kill));
        bail!("nobody joined it");
    };
    let (mut from, mut to) = joined?.0.into_split();
    let typed = async {
        while let Ok(Some(frame)) = Frame::next(&mut from).await {
            if matches!(frame, Frame::Input(_) | Frame::Size(..)) && !send(frame) {
                break;
            }
        }
        // The host ends the session of an owner who left.
        std::future::pending::<()>().await
    };
    let shown = async {
        while let Some(frame) = output.recv().await {
            if let Ok(bytes) = frame.bytes() {
                let _ = to.write_all(&bytes).await;
            }
        }
    };
    tokio::select! {
        () = shown => {}
        () = typed => {}
    }
    Ok(())
}

fn job(invocation: &Invocation, terminal: bool) -> Job {
    let mut env: Vec<(String, String)> = invocation
        .env
        .iter()
        .map(|(name, value)| (name.to_string(), value.to_string()))
        .collect();
    for (name, value) in [
        ("HOME", "/tmp"),
        ("HTTPS_PROXY", sandbox::PROXY_URL),
        ("https_proxy", sandbox::PROXY_URL),
    ] {
        env.push((name.into(), value.into()));
    }
    Job {
        program: invocation.program.clone(),
        args: invocation.args.clone(),
        env,
        terminal,
    }
}

async fn read_lines(reader: impl AsyncRead + Unpin, to: mpsc::Sender<String>) {
    let mut reader = BufReader::new(reader);
    let mut line = Vec::new();
    loop {
        line.clear();
        let limit = MAX_LINE as u64 + 1;
        match (&mut reader).take(limit).read_until(b'\n', &mut line).await {
            Ok(0) | Err(_) => return,
            Ok(_) => {}
        }
        if !line.ends_with(b"\n") && line.len() > MAX_LINE {
            if !skip_line(&mut reader).await {
                return;
            }
            continue;
        }
        let text = String::from_utf8_lossy(&line).trim_end().to_string();
        if to.send(text).await.is_err() {
            return;
        }
    }
}

async fn skip_line<R: AsyncBufRead + Unpin>(reader: &mut R) -> bool {
    let mut rest = Vec::new();
    loop {
        rest.clear();
        match (&mut *reader)
            .take(MAX_LINE as u64)
            .read_until(b'\n', &mut rest)
            .await
        {
            Ok(0) | Err(_) => return false,
            Ok(_) if rest.ends_with(b"\n") => return true,
            Ok(_) => {}
        }
    }
}

async fn read_tail(mut reader: impl AsyncRead + Unpin) -> String {
    let mut kept = Vec::new();
    let mut chunk = [0u8; 4_096];
    while let Ok(read) = reader.read(&mut chunk).await {
        if read == 0 {
            break;
        }
        kept.extend_from_slice(&chunk[..read]);
        if kept.len() > STDERR_KEPT {
            kept.drain(..kept.len() - STDERR_KEPT);
        }
    }
    String::from_utf8_lossy(&kept).trim().to_string()
}

/// Gives the sandbox's user the wake's folders, when the host is root in its container.
fn hand_over(wake: &Prepared) -> Result<()> {
    use std::os::unix::fs::lchown;

    if !nix::unistd::geteuid().is_root() {
        return Ok(());
    }
    let (uid, gid) = SANDBOX_USER;
    let give = |path: &Path| {
        lchown(path, Some(uid), Some(gid))
            .with_context(|| format!("handing {} to the sandbox", path.display()))
    };
    let mut folders = vec![wake.dir.clone(), wake.home.clone()];
    while let Some(path) = folders.pop() {
        give(&path)?;
        if std::fs::symlink_metadata(&path)?.is_dir() {
            for entry in std::fs::read_dir(&path)? {
                folders.push(entry?.path());
            }
        }
    }
    give(&wake.work)?;
    // What the host wrote there for the agent to change.
    let state = wake.agent.join(".claude.json");
    if std::fs::symlink_metadata(&state).is_ok() {
        give(&state)?;
    }
    give(&wake.agent)
}

#[cfg(test)]
mod tests;
