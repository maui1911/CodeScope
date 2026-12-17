//! The key of a service, or the password of a mailbox, that its owner approved, until the
//! connection is there. It waits in the secret store under a name nothing reads, and gets its own
//! once the host serves the connection it was typed for. So neither a crash nor a push that half
//! came through gives it to another connection, or leaves a connection without it.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::config::Repo;
use crate::connectors::Connector;
use crate::time::{DAY, Millis};

/// How long a key waits for a connection that does not come.
const WAITS: Millis = DAY;
const END: &str = ".waiting";

#[derive(Serialize, Deserialize)]
struct Waiting {
    connector: String,
    /// Where it goes, as [`goes_to`] has it.
    url: String,
    secret: String,
    key: String,
    at: Millis,
}

/// Where the key of `connector` goes, and the name of its secret; `None` for one without a key
/// that its owner types in a form.
pub fn goes_to(connector: &Connector) -> Option<(String, &str)> {
    match connector {
        Connector::Api(connection) => {
            let sign_in = connection.sign_in.as_ref()?;
            Some((connection.url.clone(), &sign_in.key().secret))
        }
        Connector::Mail(mailbox) => {
            // Both servers get it, so all of where and how counts.
            let (imap, smtp) = (&mailbox.imap, &mailbox.smtp);
            let at = format!("{} at {imap:?}, {smtp:?}", mailbox.user);
            Some((at, &mailbox.password.secret))
        }
        _ => None,
    }
}

/// Where the key typed for the form `proposal` waits: no other form's takes its place.
fn place(store: &Path, proposal: &str) -> PathBuf {
    store.join(format!(".{proposal}{END}"))
}

/// Sets `key` aside for `connector`, to be called `name`, of the form `proposal`. `Err` says
/// why it can't.
pub fn set_aside(
    store: &Path,
    proposal: &str,
    (name, connector): (&str, &Connector),
    key: &str,
    now: Millis,
) -> Result<(), String> {
    let Some((url, secret)) = goes_to(connector) else { return Ok(()) };
    match std::fs::read_to_string(store.join(secret)) {
        Ok(there) if there.trim() == key => return Ok(()),
        Ok(_) => return Err(format!("The secret store has another {secret} by now")),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(format!("The host can't read its secret store: {error}")),
    }
    let waiting = Waiting {
        connector: name.into(),
        url,
        secret: secret.into(),
        key: key.into(),
        at: now,
    };
    let text = serde_json::to_string(&waiting).map_err(|error| error.to_string())?;
    crate::ctl::keep(&place(store, proposal), &text)
        .map_err(|why| format!("The host can't write its secret store: {why:#}"))
}

/// Drops the key of the form `proposal`, whose connection is not going to be there.
pub fn drop(store: &Path, proposal: &str) {
    let _ = std::fs::remove_file(place(store, proposal));
}

/// Whether the store holds `key` as the one of `connector`.
pub fn is_kept(store: &Path, connector: &Connector, key: &str) -> bool {
    goes_to(connector).is_some_and(|(_, secret)| {
        std::fs::read_to_string(store.join(secret)).is_ok_and(|there| there.trim() == key)
    })
}

/// Gives each waiting key its name when `repo` has the connection it is for, and drops one that
/// waited too long. Only one at a time: it clears up what a stop of the host left half written.
pub fn settle(store: &Path, repo: &Repo, now: Millis) {
    for entry in std::fs::read_dir(store).into_iter().flatten().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.ends_with(&format!("{END}.new")) {
            let _ = std::fs::remove_file(entry.path());
        }
        if !name.starts_with('.') || !name.ends_with(END) {
            continue;
        }
        let read = std::fs::read_to_string(entry.path()).ok();
        let Some(waiting) = read.and_then(|text| serde_json::from_str::<Waiting>(&text).ok())
        else {
            continue;
        };
        if is_for(&waiting, repo) {
            let file = store.join(&waiting.secret);
            if !file.exists()
                && let Err(error) = crate::ctl::keep(&file, &format!("{}\n", waiting.key))
            {
                eprintln!("codescope-bots: keeping the secret {}: {error:#}", waiting.secret);
                continue;
            }
        } else if now < waiting.at + WAITS {
            continue;
        }
        let _ = std::fs::remove_file(entry.path());
    }
}

/// Whether `repo` has the connection `waiting` was typed for, and no other that reads its secret.
fn is_for(waiting: &Waiting, repo: &Repo) -> bool {
    let its = |connector: &Connector| {
        goes_to(connector).is_some_and(|(url, secret)| {
            url == waiting.url && secret == waiting.secret
        })
    };
    repo.connectors.get(&waiting.connector).is_some_and(its)
        && !repo.connectors.iter().any(|(name, connector)| {
            *name != waiting.connector && connector.secrets().contains(&waiting.secret.as_str())
        })
}
