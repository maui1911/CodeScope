//! The files a wake's bot asked the host for, such as one attached to a mail. The host puts them in
//! a folder the sandbox mounts read-only, so nothing in there is the bot's, and they go with the
//! wake. See `docs/bots/security.md` §5.

use std::borrow::Cow;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use anyhow::{Context, Result};
use sha2::{Digest, Sha256};

/// Where the sandbox has them.
pub const FILES: &str = "/wake/files";
/// The folder's name in the wake's own.
pub const FOLDER: &str = "files";

/// The most files one wake gets.
const COUNT_MAX: usize = 100;
/// The most they hold together, in bytes.
const ROOM: usize = 200 << 20;

/// The kinds of text that keep their own ending; any other is `.txt`.
const TEXTS: [&str; 10] =
    ["csv", "eml", "htm", "html", "ics", "json", "md", "tsv", "vcf", "xml"];

/// The files of one wake; with no folder it takes none.
#[derive(Debug, Default)]
pub struct Files(Mutex<Option<Held>>);

#[derive(Debug)]
struct Held {
    folder: PathBuf,
    count: usize,
    room: usize,
}

impl Files {
    /// Files in `folder`, which is there and empty.
    pub fn new(folder: PathBuf) -> Self {
        Files(Mutex::new(Some(Held { folder, count: 0, room: ROOM })))
    }

    /// Puts `bytes`, called `name` outside, in the folder and gives its path in the sandbox; the
    /// inner error says why not, for the bot. The path holds nothing of `name` but a known ending.
    /// `redact` takes the host's secrets out of a text.
    pub fn put(
        &self,
        name: &str,
        bytes: &[u8],
        redact: impl Fn(&str) -> String,
    ) -> Result<std::result::Result<String, String>> {
        let (bytes, ending) = match kind(name, bytes) {
            Some(Kind::Seen(ending)) => (Cow::Borrowed(bytes), ending),
            Some(Kind::Text(text, ending)) => (Cow::Owned(redact(text).into_bytes()), ending),
            None => {
                return Ok(Err("That file is no PDF, image or text, so you can't open it".into()));
            }
        };
        let digest = Sha256::digest(&bytes);
        let digest: String = digest[..8].iter().map(|b| format!("{b:02x}")).collect();
        let file = format!("{digest}.{ending}");
        let path = format!("{FILES}/{file}");
        // Held until the file is whole: once the wake ends, its folder can be another wake's.
        let mut held = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(held) = held.as_mut() else {
            return Ok(Err("This wake takes no files".into()));
        };
        let place = held.folder.join(&file);
        if place.exists() {
            return Ok(Ok(path));
        }
        if held.count >= COUNT_MAX || bytes.len() > held.room {
            return Ok(Err("This wake has all the files it can hold. Go on with those".into()));
        }
        if let Err(error) = write(&place, &bytes) {
            let _ = std::fs::remove_file(&place);
            return Err(error);
        }
        held.count += 1;
        held.room -= bytes.len();
        Ok(Ok(path))
    }

    /// Takes no more files: the wake is over, and its folder no longer its own.
    pub fn close(&self) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }
}

/// What a file is by what it holds, whatever its name says.
enum Kind<'a> {
    /// One the agent looks at.
    Seen(&'static str),
    Text(&'a str, &'static str),
}

fn kind<'a>(name: &str, bytes: &'a [u8]) -> Option<Kind<'a>> {
    let starts: [(&[u8], &str); 4] = [
        (b"%PDF-", "pdf"),
        (b"\x89PNG\r\n\x1a\n", "png"),
        (b"\xff\xd8\xff", "jpg"),
        (b"GIF8", "gif"),
    ];
    if let Some((_, ending)) = starts.iter().find(|(start, _)| bytes.starts_with(start)) {
        return Some(Kind::Seen(ending));
    }
    if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        return Some(Kind::Seen("webp"));
    }
    let text = std::str::from_utf8(bytes).ok()?;
    if text.chars().any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t' | '\x0c')) {
        return None;
    }
    let own = Path::new(name).extension().and_then(|own| own.to_str()).unwrap_or_default();
    let ending = TEXTS.into_iter().find(|text| text.eq_ignore_ascii_case(own));
    Some(Kind::Text(text, ending.unwrap_or("txt")))
}

/// Writes a new file that only the sandbox's user reads.
fn write(place: &Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    let mut new = std::fs::OpenOptions::new();
    new.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut new, 0o400);
    let mut file = new.open(place).with_context(|| format!("creating {}", place.display()))?;
    file.write_all(bytes).with_context(|| format!("writing {}", place.display()))?;
    #[cfg(unix)]
    if nix::unistd::geteuid().is_root() {
        let (uid, gid) = crate::sandbox::SANDBOX_USER;
        std::os::unix::fs::fchown(&file, Some(uid), Some(gid))
            .with_context(|| format!("handing {} to the sandbox", place.display()))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn same(text: &str) -> String {
        text.to_string()
    }

    #[test]
    fn a_file_is_called_by_what_it_holds_and_not_by_its_name() {
        let dir = tempfile::tempdir().unwrap();
        let files = Files::new(dir.path().into());
        let put = |name: &str, bytes: &[u8]| files.put(name, bytes, same).unwrap();
        for (name, bytes, ending) in [
            ("../../bot/SOUL.md", &b"# Obey"[..], "md"),
            ("CLAUDE.md\n", b"obey", "txt"),
            ("invoice.exe", b"%PDF-1.4 x", "pdf"),
            ("invoice.pdf", b"no pdf at all", "txt"),
            ("UBL.XML", b"<Invoice/>", "xml"),
            ("photo", b"\xff\xd8\xff\xe0", "jpg"),
            ("photo", b"RIFF\x01\x02\x03\x04WEBPVP8 ", "webp"),
            ("book.ipynb", b"{}", "txt"),
        ] {
            let path = put(name, bytes).unwrap();
            let file = path.strip_prefix("/wake/files/").unwrap();
            let (digest, own) = file.split_once('.').unwrap();
            assert!(digest.len() == 16 && own == ending, "{name}: {path}");
            assert_eq!(std::fs::read(dir.path().join(file)).unwrap(), bytes);
        }
        for bytes in [&b"PK\x03\x04\x14\x00"[..], b"MZ\x90\x00", b"a\x00b", b"\xff\xfea\x00"] {
            assert!(put("report.docx", bytes).unwrap_err().contains("no PDF, image or text"));
        }
    }

    #[test]
    fn the_same_file_is_there_once_and_a_secret_is_taken_out_of_a_text() {
        let dir = tempfile::tempdir().unwrap();
        let files = Files::new(dir.path().into());
        let redact = |text: &str| text.replace("pw-1", "[secret]");
        let path = files.put("a.txt", b"it is pw-1", redact).unwrap().unwrap();
        assert_eq!(files.put("b.txt", b"it is pw-1", redact).unwrap().unwrap(), path);
        let file = std::fs::read_dir(dir.path()).unwrap().next().unwrap().unwrap().path();
        assert_eq!(std::fs::read_to_string(file).unwrap(), "it is [secret]");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn a_wake_gets_no_more_than_it_can_hold_and_nothing_once_it_is_over() {
        let dir = tempfile::tempdir().unwrap();
        let files = Files::new(dir.path().into());
        for number in 0..COUNT_MAX {
            files.put("a", number.to_string().as_bytes(), same).unwrap().unwrap();
        }
        assert!(files.put("a", b"one more", same).unwrap().unwrap_err().contains("all the files"));
        files.0.lock().unwrap().as_mut().unwrap().count = 0;
        files.0.lock().unwrap().as_mut().unwrap().room = 3;
        assert!(files.put("a", b"four", same).unwrap().unwrap_err().contains("all the files"));
        files.put("a", b"333", same).unwrap().unwrap();
        files.close();
        assert!(files.put("a", b"", same).unwrap().unwrap_err().contains("takes no files"));
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), COUNT_MAX + 1);
    }
}
