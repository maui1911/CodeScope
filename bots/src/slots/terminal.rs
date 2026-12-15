//! `codescope-bots terminal SOCKET`: joins the owner's terminal to an attached session's, whose
//! frames come over the host's socket.

use std::io::{Read, Write};
use std::os::fd::{AsFd, AsRawFd};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use nix::sys::termios::{self, SetArg, Termios};

use super::frames::Frame;

/// Carries the terminal over until the session ends; returns its exit code.
pub fn join(socket: &Path) -> Result<i32> {
    let mut stream = UnixStream::connect(socket)
        .with_context(|| format!("joining the session at {}", socket.display()))?;
    let _raw = Raw::on();
    let mut sizes = stream.try_clone()?;
    std::thread::spawn(move || {
        let mut last = None;
        loop {
            let now = size();
            if let Some((rows, columns)) = now.filter(|_| now != last)
                && Frame::Size(rows, columns).write(&mut sizes).is_err()
            {
                return;
            }
            last = now;
            std::thread::sleep(Duration::from_millis(250));
        }
    });
    let mut typed = stream.try_clone()?;
    std::thread::spawn(move || {
        let mut chunk = [0u8; 4096];
        while let Ok(read @ 1..) = std::io::stdin().read(&mut chunk) {
            if Frame::Input(chunk[..read].to_vec()).write(&mut typed).is_err() {
                return;
            }
        }
    });
    let mut out = std::io::stdout();
    while let Some(frame) = Frame::read(&mut stream)? {
        match frame {
            Frame::Out(bytes) | Frame::Err(bytes) => {
                out.write_all(&bytes)?;
                out.flush()?;
            }
            Frame::Exit(code) => return Ok(code.unwrap_or(1)),
            _ => {}
        }
    }
    bail!("the session's sandbox went away, or the host stopped")
}

/// The owner's terminal in raw mode, put back when this goes.
struct Raw(Termios);

impl Raw {
    fn on() -> Option<Self> {
        let stdin = std::io::stdin();
        let before = termios::tcgetattr(stdin.as_fd()).ok()?;
        let mut raw = before.clone();
        termios::cfmakeraw(&mut raw);
        termios::tcsetattr(stdin.as_fd(), SetArg::TCSANOW, &raw).ok()?;
        Some(Raw(before))
    }
}

impl Drop for Raw {
    fn drop(&mut self) {
        let _ = termios::tcsetattr(std::io::stdin().as_fd(), SetArg::TCSANOW, &self.0);
    }
}

fn size() -> Option<(u16, u16)> {
    let mut size = libc::winsize { ws_row: 0, ws_col: 0, ws_xpixel: 0, ws_ypixel: 0 };
    let stdin = std::io::stdin();
    // SAFETY: the descriptor is open and `size` lives through the call.
    let asked = unsafe { libc::ioctl(stdin.as_raw_fd(), libc::TIOCGWINSZ as _, &mut size) };
    (asked == 0 && size.ws_row > 0).then_some((size.ws_row, size.ws_col))
}
