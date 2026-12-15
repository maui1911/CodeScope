//! The sandbox's own side, `codescope-bots sandboxed`: the root process of a sandbox container.
//! It takes one job from the host, runs it as the sandbox's user, and ends; the container ends
//! with it, and Docker starts it again empty.

use std::io::{Read, Write};
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use nix::sys::signal::{Signal, kill};
use nix::unistd::Pid;

use super::frames::{Frame, Job};
use crate::runner::Stop;
use crate::sandbox::{self, SANDBOX_USER};

const CHUNK: usize = 16 * 1024;
const RETRY: Duration = Duration::from_millis(500);
const SWEEP: Duration = Duration::from_secs(10);

/// How a job's process starts and what is left of it goes; tests run it on a machine that is no
/// sandbox.
pub struct Ways {
    /// What goes before the job's program.
    pub before: Vec<String>,
    /// Whose process it is; the caller's own when absent.
    pub user: Option<(u32, u32)>,
    /// Its folder.
    pub folder: &'static str,
    /// Ends every process the job left behind.
    pub sweep: fn(),
    /// Ends this process, when the host is gone in the middle of a job.
    pub leave: fn(),
}

/// Serves one job from the host's socket. Refuses to run anywhere but in a container of its own,
/// as it ends every process it finds.
pub fn serve(socket: &Path) -> Result<()> {
    alone()?;
    own_folders(socket)?;
    let ways = Ways {
        before: [sandbox::BINARY, "sandbox", "--"].map(String::from).into(),
        user: Some(SANDBOX_USER),
        folder: "/work",
        sweep,
        leave: || std::process::exit(0),
    };
    loop {
        // Until the host is there, and again when it went away before it had a job.
        if let Ok(stream) = UnixStream::connect(socket)
            && one_job(stream, &ways)?
        {
            return Ok(());
        }
        std::thread::sleep(RETRY);
    }
}

/// Refuses a container that holds the host's whole volume where its own folder should be: a Docker
/// before 26 leaves out a mount's `subpath` without a word.
fn own_folders(socket: &Path) -> Result<()> {
    if socket.parent().is_some_and(|job| job.join("slots").exists()) {
        bail!("this Docker gives a sandbox the host's whole volume; it takes Docker 26 or newer");
    }
    Ok(())
}

fn alone() -> Result<()> {
    let own = std::process::id();
    for entry in std::fs::read_dir("/proc").context("reading /proc")?.flatten() {
        let Ok(pid) = entry.file_name().to_string_lossy().parse::<u32>() else { continue };
        if pid != 1 && pid != own {
            bail!("codescope-bots sandboxed runs only as a sandbox container's own process");
        }
    }
    Ok(())
}

/// Kills everything in the container but its init and this process, until nothing is left.
fn sweep() {
    let until = Instant::now() + SWEEP;
    while kill(Pid::from_raw(-1), Signal::SIGKILL).is_ok() && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Says which build this is, and runs the job the host sends; false when it sent none.
pub fn one_job(mut stream: UnixStream, ways: &Ways) -> Result<bool> {
    Frame::Hello(crate::VERSION.into()).write(&mut stream)?;
    let Some(Frame::Job(job)) = Frame::read(&mut stream)? else {
        return Ok(false);
    };
    let to_host = Arc::new(Mutex::new(stream.try_clone()?));
    let started = match job.terminal {
        true => with_terminal(&job, ways, &to_host),
        false => with_pipes(&job, ways, &to_host),
    };
    let (mut child, pumps, terminal) = match started {
        Ok(started) => started,
        Err(error) => {
            let mut to_host = lock(&to_host);
            Frame::Err(format!("{error:#}").into_bytes()).write(&mut *to_host)?;
            Frame::Exit(None).write(&mut *to_host)?;
            return Ok(true);
        }
    };
    let pid = Pid::from_raw(child.id() as i32);
    let (sweep, leave) = (ways.sweep, ways.leave);
    let over = Arc::new(Mutex::new(false));
    let seen = over.clone();
    std::thread::spawn(move || {
        let terminal = terminal.map(std::fs::File::from);
        let typed = terminal.as_ref().and_then(|terminal| terminal.try_clone().ok()).map(typist);
        while let Ok(Some(frame)) = Frame::read(&mut stream) {
            match frame {
                // Reaped, its number may be another's.
                Frame::Signal(how) if !*lock(&seen) => {
                    let _ = kill(pid, signal(how));
                }
                Frame::Input(bytes) => {
                    if let Some(typed) = &typed {
                        let _ = typed.send(bytes);
                    }
                }
                Frame::Size(rows, columns) => {
                    if let Some(terminal) = &terminal {
                        resize(terminal, rows, columns);
                    }
                }
                _ => {}
            }
        }
        // The host is gone, or wants no more of this: the container ends with this process.
        if !*lock(&seen) {
            let _ = kill(pid, Signal::SIGKILL);
            sweep();
            leave();
        }
    });
    let status = child.wait().context("waiting for the agent")?;
    *lock(&over) = true;
    sweep();
    for pump in pumps {
        let _ = pump.join();
    }
    if let Some(signal) = status.signal() {
        let said = format!("\nthe agent ended on signal {signal}");
        Frame::Err(said.into_bytes()).write(&mut *lock(&to_host))?;
    }
    Frame::Exit(status.code()).write(&mut *lock(&to_host))?;
    Ok(true)
}

/// Types into the terminal on a thread of its own: an agent that reads nothing fills it, and the
/// host's word to stop has to come through all the same.
fn typist(mut terminal: std::fs::File) -> std::sync::mpsc::Sender<Vec<u8>> {
    let (typed, to_type) = std::sync::mpsc::channel::<Vec<u8>>();
    std::thread::spawn(move || {
        while let Ok(bytes) = to_type.recv() {
            if terminal.write_all(&bytes).is_err() {
                return;
            }
        }
    });
    typed
}

type Started = (Child, Vec<std::thread::JoinHandle<()>>, Option<OwnedFd>);
type ToHost = Arc<Mutex<UnixStream>>;

fn command(job: &Job, ways: &Ways) -> Command {
    let mut words = ways.before.iter().chain([&job.program]).chain(&job.args);
    let mut command = Command::new(words.next().unwrap_or(&job.program));
    command.args(words).current_dir(ways.folder).envs(job.env.iter().cloned());
    if let Some((uid, gid)) = ways.user {
        command.uid(uid).gid(gid);
    }
    command
}

fn with_pipes(job: &Job, ways: &Ways, to_host: &ToHost) -> Result<Started> {
    let mut child = command(job, ways)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("starting the agent")?;
    let out = child.stdout.take().context("the agent's stdout")?;
    let err = child.stderr.take().context("the agent's stderr")?;
    let pumps = vec![pump(out, to_host, Frame::Out), pump(err, to_host, Frame::Err)];
    Ok((child, pumps, None))
}

fn with_terminal(job: &Job, ways: &Ways, to_host: &ToHost) -> Result<Started> {
    let pty = nix::pty::openpty(None, None).context("opening a terminal")?;
    // Root made it; the agent may open it again by its name.
    nix::sys::stat::fchmod(&pty.slave, nix::sys::stat::Mode::from_bits_truncate(0o666))?;
    let mut command = command(job, ways);
    command
        .stdin(pty.slave.try_clone()?)
        .stdout(pty.slave.try_clone()?)
        .stderr(pty.slave);
    // SAFETY: both are plain system calls on the child's own stdin, which allocate nothing.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() < 0 || libc::ioctl(0, libc::TIOCSCTTY as _, 0) < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let child = command.spawn().context("starting the agent")?;
    // This side's copies of the terminal go with it, or its end would never be seen.
    drop(command);
    let from = std::fs::File::from(pty.master.try_clone()?);
    Ok((child, vec![pump(from, to_host, Frame::Out)], Some(pty.master)))
}

fn pump(
    mut from: impl Read + Send + 'static,
    to_host: &ToHost,
    frame: fn(Vec<u8>) -> Frame,
) -> std::thread::JoinHandle<()> {
    let to_host = to_host.clone();
    std::thread::spawn(move || {
        let mut chunk = [0u8; CHUNK];
        // A terminal whose last process is gone reads as an error.
        while let Ok(read @ 1..) = from.read(&mut chunk) {
            if frame(chunk[..read].to_vec()).write(&mut *lock(&to_host)).is_err() {
                break;
            }
        }
    })
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn signal(how: Stop) -> Signal {
    match how {
        Stop::Interrupt => Signal::SIGINT,
        Stop::Terminate => Signal::SIGTERM,
        Stop::Kill => Signal::SIGKILL,
    }
}

fn resize(terminal: &impl AsRawFd, rows: u16, columns: u16) {
    let size = libc::winsize { ws_row: rows, ws_col: columns, ws_xpixel: 0, ws_ypixel: 0 };
    // SAFETY: the descriptor is open and `size` lives through the call.
    unsafe { libc::ioctl(terminal.as_raw_fd(), libc::TIOCSWINSZ as _, &size) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_runs_nowhere_but_in_a_container_with_only_its_own_folders() {
        assert!(alone().is_err(), "this machine runs more than a sandbox does");
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("job.sock");
        own_folders(&socket).unwrap();
        std::fs::create_dir(dir.path().join("slots")).unwrap();
        let why = own_folders(&socket).unwrap_err().to_string();
        assert!(why.contains("Docker 26"), "{why}");
    }
}
