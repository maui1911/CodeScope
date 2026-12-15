//! What the host and a sandbox say to each other over the sandbox's socket: one byte for the
//! kind, four for the length, then the bytes.

use std::io::{Read, Write};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt};

use crate::runner::Stop;

const MAX: usize = 1024 * 1024;

/// What a sandbox is asked to run, as the sandbox's own user.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Job {
    pub program: String,
    pub args: Vec<String>,
    /// Variables on top of the image's own; they hold the wake's credential.
    pub env: Vec<(String, String)>,
    /// Whether it gets a terminal.
    pub terminal: bool,
}

/// Without what its variables hold.
impl std::fmt::Debug for Job {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Job({} {:?}, terminal: {})", self.program, self.args, self.terminal)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Frame {
    /// A sandbox that holds nothing yet says which build it is.
    Hello(String),
    Job(Job),
    Out(Vec<u8>),
    Err(Vec<u8>),
    /// The program ended and nothing it started runs any more.
    Exit(Option<i32>),
    Input(Vec<u8>),
    /// The terminal's rows and columns.
    Size(u16, u16),
    Signal(Stop),
}

impl Frame {
    fn parts(&self) -> Result<(u8, Vec<u8>)> {
        Ok(match self {
            Frame::Hello(version) => (b'h', version.as_bytes().to_vec()),
            Frame::Job(job) => (b'j', serde_json::to_vec(job)?),
            Frame::Out(bytes) => (b'o', bytes.clone()),
            Frame::Err(bytes) => (b'e', bytes.clone()),
            Frame::Exit(code) => (b'x', serde_json::to_vec(code)?),
            Frame::Input(bytes) => (b'i', bytes.clone()),
            Frame::Size(rows, columns) => (b'r', serde_json::to_vec(&(rows, columns))?),
            Frame::Signal(how) => (b's', vec![*how as u8]),
        })
    }

    fn of(kind: u8, bytes: Vec<u8>) -> Result<Self> {
        Ok(match kind {
            b'h' => Frame::Hello(String::from_utf8(bytes)?),
            b'j' => Frame::Job(serde_json::from_slice(&bytes)?),
            b'o' => Frame::Out(bytes),
            b'e' => Frame::Err(bytes),
            b'x' => Frame::Exit(serde_json::from_slice(&bytes)?),
            b'i' => Frame::Input(bytes),
            b'r' => {
                let (rows, columns) = serde_json::from_slice(&bytes)?;
                Frame::Size(rows, columns)
            }
            b's' => Frame::Signal(match bytes[..] {
                [b] if b == Stop::Interrupt as u8 => Stop::Interrupt,
                [b] if b == Stop::Terminate as u8 => Stop::Terminate,
                [b] if b == Stop::Kill as u8 => Stop::Kill,
                _ => bail!("no signal {bytes:?}"),
            }),
            _ => bail!("no frame of kind {kind}"),
        })
    }

    /// The frame as it goes over the socket.
    pub fn bytes(&self) -> Result<Vec<u8>> {
        let (kind, payload) = self.parts()?;
        if payload.len() > MAX {
            bail!("a frame of {} bytes is too long", payload.len());
        }
        let mut all = Vec::with_capacity(payload.len() + 5);
        all.push(kind);
        all.extend((payload.len() as u32).to_be_bytes());
        all.extend(payload);
        Ok(all)
    }

    pub fn write(&self, to: &mut impl Write) -> Result<()> {
        to.write_all(&self.bytes()?).context("writing a frame")
    }

    /// The next frame; `None` once the other side is gone.
    pub fn read(from: &mut impl Read) -> Result<Option<Self>> {
        let mut head = [0u8; 5];
        if from.read_exact(&mut head).is_err() {
            return Ok(None);
        }
        let mut payload = vec![0u8; length(&head)?];
        if from.read_exact(&mut payload).is_err() {
            return Ok(None);
        }
        Self::of(head[0], payload).map(Some)
    }

    /// [`Frame::read`] for the host's side. Not for a `select!`: a read it drops halfway loses
    /// its place.
    pub async fn next(from: &mut (impl AsyncRead + Unpin)) -> Result<Option<Self>> {
        let mut head = [0u8; 5];
        if from.read_exact(&mut head).await.is_err() {
            return Ok(None);
        }
        let mut payload = vec![0u8; length(&head)?];
        if from.read_exact(&mut payload).await.is_err() {
            return Ok(None);
        }
        Self::of(head[0], payload).map(Some)
    }
}

fn length(head: &[u8; 5]) -> Result<usize> {
    let length = u32::from_be_bytes([head[1], head[2], head[3], head[4]]) as usize;
    if length > MAX {
        bail!("a frame of {length} bytes is too long");
    }
    Ok(length)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_frame_reads_back_and_one_too_long_is_refused() {
        let job = Job {
            program: "claude".into(),
            args: vec!["-p".into(), "wake 7".into()],
            env: vec![("CLAUDE_CODE_OAUTH_TOKEN".into(), "s3cret".into())],
            terminal: true,
        };
        assert!(!format!("{job:?}").contains("s3cret"));
        let frames = [
            Frame::Hello("codescope-bots 0.1.0".into()),
            Frame::Job(job),
            Frame::Out(vec![0, 255, b'\n']),
            Frame::Err(vec![]),
            Frame::Exit(None),
            Frame::Exit(Some(3)),
            Frame::Input(b"y\r".to_vec()),
            Frame::Size(50, 200),
            Frame::Signal(Stop::Interrupt),
            Frame::Signal(Stop::Kill),
        ];
        let mut wire = Vec::new();
        for frame in &frames {
            frame.write(&mut wire).unwrap();
        }
        let mut from = &wire[..];
        for frame in &frames {
            assert_eq!(Frame::read(&mut from).unwrap().as_ref(), Some(frame));
        }
        assert_eq!(Frame::read(&mut from).unwrap(), None);
        assert!(Frame::read(&mut &[b'o', 255, 255, 255, 255][..]).is_err());
        assert!(Frame::Out(vec![0; MAX + 1]).bytes().is_err());
    }
}
