//! Making a bot and taking one away. A new bot is a commit with a `bot.json` that reaches nothing
//! and no `SOUL.md`; as long as it has none, a chat with its owner is its interview. See
//! `docs/bots/new-bot.md`.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use anyhow::Result;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::claude::BACKEND;
use crate::config::{Repo, is_bot_id};
use crate::devices::sha256;
use crate::git::Git;
use crate::publish::{Change, Edit, Refused};
use crate::reads::clip;
use crate::store;
use crate::time::Millis;
use crate::{cases, wakes, written};

const INTERVIEW: &str = include_str!("interview.md");
/// The most characters of a bot's name.
pub(crate) const NAME_MAX: usize = 40;
const ID_MAX: usize = 32;
/// The most lines the interview lists of what the host has, of each kind.
const LISTED: usize = 50;

/// The most characters of each such line.
const LINE_MAX: usize = 300;
/// What follows the bot's id in the title of the commit that makes it.
const MADE: &str = "): new bot";

/// What `bot.json` says a new bot is for, until it knows.
pub const PURPOSE: &str = "New: finding out what it is for";

/// The name of a new bot as its owner typed it, trimmed; `Err` says why it will not do.
pub fn name(text: &str) -> Result<String, String> {
    let name = text.trim();
    written::line(name, "The name", NAME_MAX)?;
    if slug(name).is_empty() {
        return Err("The name needs a letter from a to z, or a digit".into());
    }
    Ok(name.to_string())
}

/// `name` as a bot's id: lowercase letters and digits, and `-` for the rest.
fn slug(name: &str) -> String {
    let mut id = String::new();
    for c in name.chars() {
        match c.to_ascii_lowercase() {
            c @ ('a'..='z' | '0'..='9') => id.push(c),
            _ if id.is_empty() || id.ends_with('-') => {}
            _ => id.push('-'),
        }
    }
    id.truncate(ID_MAX);
    id.trim_end_matches('-').to_string()
}

/// Whether two names give one id, so that no host has both.
pub(crate) fn same_name(one: &str, other: &str) -> bool {
    slug(one) == slug(other)
}

/// The ids a new bot cannot get: those of the bots that have cases, since a bot's cases are its
/// past, and of the ones the host serves now.
pub fn taken(conn: &Connection, repo: &Repo) -> Result<BTreeSet<String>> {
    let mut stmt = conn.prepare("SELECT DISTINCT bot FROM cases")?;
    let mut taken = stmt
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<BTreeSet<String>>>()?;
    taken.extend(repo.bots.keys().cloned());
    Ok(taken)
}

/// The `n`th id to try for a bot whose name gives `base`.
fn nth_id(base: &str, n: usize) -> String {
    if n == 1 {
        return base.to_string();
    }
    let end = format!("-{n}");
    let keep = base.len().min(ID_MAX - end.len());
    format!("{}{end}", base[..keep].trim_end_matches('-'))
}

/// A bot to make.
#[derive(Debug, Clone)]
pub struct Newborn {
    /// What it is called.
    pub name: String,
    /// What it is for, when that is known.
    pub purpose: Option<String>,
    /// Whether it takes what the owner sends to no other bot, as `default_bot` of `owner.json`.
    pub by_default: bool,
}

/// The commit that makes the bot `born`, as `device` asked with `request`, under an id that
/// is not in `taken`. The commit it goes on decides: when that has the bot of this request, under
/// whatever name, nothing changes; when it has another of this name, under whatever id, or another
/// that is the default, the change is refused.
pub fn make(born: Newborn, taken: BTreeSet<String>, device: &str, request: &str) -> Change {
    // A digest, as the device chooses what its request is called.
    let asked = format!("Request: {}", &sha256(request)[..32]);
    let Newborn { name, purpose, by_default } = born;
    let purpose = purpose.unwrap_or_else(|| PURPOSE.to_string());
    let device = device.to_string();
    Arc::new(move |git: &Git, head: &str| {
        let edit = |id: String, files| {
            let message = format!("bot({id}{MADE}\n\nAccepted-By: {device}\n{asked}\n");
            Edit { files, bot: (name.clone(), id), message }
        };
        if let Some(commit) = git.find(&asked)? {
            let message = git.info(&commit)?.message;
            let id = message.strip_prefix("bot(").and_then(|rest| rest.split_once(MADE));
            return Ok(match id {
                Some((id, _)) if !git.files(head, &format!("bots/{id}"))?.is_empty() => {
                    Ok(edit(id.to_string(), Vec::new()))
                }
                _ => Err(Refused::not_served()),
            });
        }
        let there = || {
            let why = format!("There is a bot called {name} already.");
            Ok(Err(Refused::new("bot_exists", why)))
        };
        // The folder of a bot need not be called after it.
        for file in git.files(head, "bots")?.iter().filter(|file| file.ends_with("/bot.json")) {
            let held: serde_json::Value =
                serde_json::from_str(&git.read(head, file)?.unwrap_or_default()).unwrap_or_default();
            if held["name"].as_str().is_some_and(|held| same_name(held, &name)) {
                return there();
            }
        }
        let base = slug(&name);
        let mut n = 1;
        let id = loop {
            let id = nth_id(&base, n);
            if !git.files(head, &format!("bots/{id}"))?.is_empty() {
                return there();
            }
            if is_bot_id(&id) && !taken.contains(&id) {
                break id;
            }
            n += 1;
        };
        let Some(host) = git.read(head, "host.json")? else {
            return Ok(Err(Refused::new("repo_refused", "The bots repo has no host.json.")));
        };
        let config = json!({
            "name": name, "purpose": purpose, "backend": { "agent": backend(&host) },
        });
        let text = format!("{}\n", serde_json::to_string_pretty(&config)?);
        let mut files = vec![(format!("bots/{id}/bot.json"), Some(text))];
        if by_default {
            let owner = git.read(head, "owner.json")?.unwrap_or_default();
            match with_default(&owner, &id) {
                Ok(text) => files.push(("owner.json".to_string(), Some(text))),
                Err(refused) => return Ok(Err(refused)),
            }
        }
        Ok(Ok(edit(id, files)))
    })
}

/// `owner.json` as it stands, with `id` as its `default_bot`; refused when it names one.
fn with_default(owner: &str, id: &str) -> Result<String, Refused> {
    let unread = || Refused::new("repo_refused", "The host can't read the bots repo's owner.json.");
    let held: serde_json::Value = serde_json::from_str(owner).map_err(|_| unread())?;
    let fields = held.as_object().ok_or_else(unread)?;
    match fields.get("default_bot") {
        None => {}
        Some(serde_json::Value::Null) => {
            let mut held = held;
            held["default_bot"] = json!(id);
            let text = serde_json::to_string_pretty(&held).map_err(|_| unread())?;
            return Ok(format!("{text}\n"));
        }
        Some(other) => {
            let other = other.as_str().unwrap_or_default();
            return Err(Refused::new(
                "default_bot",
                format!("{other} takes what you send to no other bot already."),
            ));
        }
    }
    // Written in where it goes, so that the rest of the owner's file stays as they wrote it.
    let comma = if fields.is_empty() { "\n" } else { "," };
    Ok(owner.replacen('{', &format!("{{\n  \"default_bot\": {}{comma}", json!(id)), 1))
}

/// The backend a new bot runs on: the subscription's, or else the first that `host.json` lists.
fn backend(host: &str) -> String {
    let host: serde_json::Value = serde_json::from_str(host).unwrap_or_default();
    let listed = host["backends"].as_object();
    listed
        .filter(|all| !all.contains_key(BACKEND))
        .and_then(|all| all.keys().next().cloned())
        .unwrap_or_else(|| BACKEND.to_string())
}

/// The commit that takes the bot `id`, called `name`, out of the bots repo, as `device` asked.
pub fn remove(id: &str, name: &str, device: &str) -> Change {
    let bot = (name.to_string(), id.to_string());
    let message = format!("bot({id}): removed\n\nAccepted-By: {device}\n");
    Arc::new(move |git: &Git, head: &str| {
        let there = git.files(head, &format!("bots/{}", bot.1))?;
        let files = there.into_iter().map(|path| (path, None)).collect();
        Ok(Ok(Edit { files, bot: bot.clone(), message: message.clone() }))
    })
}

/// Writes down that `by` removes the bot `id`, and holds its wakes back until that is settled.
/// Refused while one runs, since what that wake still does would be in the name of a bot that is
/// gone. It has nothing to do with the pause the owner sets.
pub fn hold(conn: &Connection, id: &str, by: &str) -> Result<Result<(), Refused>> {
    let running = "SELECT 1 FROM wakes WHERE bot = ?1 AND status = 'running' LIMIT 1";
    if store::optional_i64(conn, running, [id])?.is_some() {
        return Ok(Err(Refused::new(
            "bot_working",
            "The bot is working now. Try again when it is done.",
        )));
    }
    mark(conn, id, &Leaving { by: by.to_string(), held: true })?;
    Ok(Ok(()))
}

/// Lets the bot's wakes start again after a removal that failed. The mark stays until the sync
/// knows that the remote did not take it after all.
pub fn let_go(conn: &Connection, id: &str) -> Result<()> {
    match leaving(conn)?.remove(id) {
        Some(left) => mark(conn, id, &Leaving { held: false, ..left }),
        None => Ok(()),
    }
}

/// After a start: lets go of every bot whose removal the last stop cut short, so that none waits
/// for a remote that may be away. The sync finds out which of them are gone.
pub fn recover(conn: &Connection) -> Result<()> {
    for id in open_removals(conn)? {
        let_go(conn, &id)?;
    }
    Ok(())
}

/// Whether the bot `id` is being removed, so that no wake of it may start.
pub fn is_held(conn: &Connection, id: &str) -> Result<bool> {
    Ok(leaving(conn)?.get(id).is_some_and(|left| left.held))
}

/// Finishes the removals that a stop or a failed push left open: closes the cases of a bot that
/// `repo` no longer has. Of the bots in `stay`, whose removal was open before the host read the
/// newest `repo`, one that is still there was not removed after all.
pub fn settle(
    conn: &Connection,
    repo: &Repo,
    stay: &BTreeSet<String>,
    now: Millis,
) -> Result<()> {
    for (id, left) in leaving(conn)? {
        if !repo.bots.contains_key(&id) {
            gone(conn, &id, &left.by, now)?;
        } else if stay.contains(&id) {
            unmark(conn, &id)?;
        }
    }
    Ok(())
}

/// The bots whose removal is not settled.
pub fn open_removals(conn: &Connection) -> Result<BTreeSet<String>> {
    Ok(leaving(conn)?.into_keys().collect())
}

/// A removal that is not settled, under `leaving/<bot>` in `host_meta`.
#[derive(Serialize, Deserialize)]
struct Leaving {
    by: String,
    held: bool,
}

const LEAVING: &str = "leaving/";

fn leaving(conn: &Connection) -> Result<BTreeMap<String, Leaving>> {
    let mut stmt = conn.prepare("SELECT key, value FROM host_meta WHERE key GLOB 'leaving/*'")?;
    let rows = stmt.query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))?;
    rows.map(|row| {
        let (key, value) = row?;
        Ok((key.trim_start_matches(LEAVING).to_string(), serde_json::from_str(&value)?))
    })
    .collect()
}

fn mark(conn: &Connection, id: &str, left: &Leaving) -> Result<()> {
    conn.execute(
        "INSERT INTO host_meta (key, value) VALUES (?1, ?2)
         ON CONFLICT (key) DO UPDATE SET value = excluded.value",
        [format!("{LEAVING}{id}"), serde_json::to_string(left)?],
    )?;
    Ok(())
}

fn unmark(conn: &Connection, id: &str) -> Result<()> {
    conn.execute("DELETE FROM host_meta WHERE key = ?1", [format!("{LEAVING}{id}")])?;
    Ok(())
}

/// Closes what the removed bot `id` left open. Its cases stay, to be read.
pub fn gone(conn: &Connection, id: &str, by: &str, now: Millis) -> Result<()> {
    let open: Vec<i64> = {
        let sql = "SELECT id FROM cases WHERE bot = ?1 AND status != 'resolved' ORDER BY id";
        let mut stmt = conn.prepare(sql)?;
        let rows = stmt.query_map([id], |row| row.get(0))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    for case in open {
        cases::resolve(conn, case, by, now)?;
    }
    wakes::set_paused(conn, id, false, now)?;
    store::log(conn, now, "bot.removed", json!({ "bot": id, "by": by }))?;
    unmark(conn, id)
}

/// What the bot `id` without a soul is told in a chat with its owner: how to find out what it is
/// for, and what this host has.
pub fn interview(repo: &Repo, id: &str) -> String {
    let mut out = INTERVIEW.to_string();
    if crate::chief::is(repo, id) {
        out.push_str(crate::chief::INTERVIEW);
    }
    let mut list = |what: &str, all: &mut dyn Iterator<Item = String>| {
        out.push_str(&format!("\n{what}:\n"));
        let mut all = all.peekable();
        if all.peek().is_none() {
            out.push_str("- none\n");
        }
        for line in all.by_ref().take(LISTED) {
            out.push_str(&format!("- {}\n", clip(&line, LINE_MAX)));
        }
        if all.next().is_some() {
            out.push_str("- and more\n");
        }
    };
    let others = repo.bots.values().filter(|bot| bot.soul && bot.id != id);
    list(
        "Your owner's other bots",
        &mut others
            .map(|bot| format!("{}: {}. {}", bot.id, bot.config.name, bot.config.purpose)),
    );
    list(
        "Services that are connected and can wake a bot",
        &mut repo.connectors.iter().filter_map(|(name, what)| match what.events() {
            Some([]) => None,
            Some(events) => Some(format!("{name} ({}): {}", what.kind(), events.join(", "))),
            None => Some(format!("{name} ({})", what.kind())),
        }),
    );
    list(
        "Read commands a bot can be given",
        &mut repo.reads.iter().map(|(id, read)| format!("{id}: {}", read.display())),
    );
    let look_ups = repo.look_ups.iter();
    list(
        "Reads of a connected service a bot can be given",
        &mut look_ups.map(|(id, read)| format!("{id}: {}", crate::connection::told(read))),
    );
    list(
        "Repositories whose source code a bot can be let read",
        &mut crate::code::sources(&repo.host, &repo.connectors).into_keys(),
    );
    list(
        "Actions a bot can be given",
        &mut repo
            .actions
            .iter()
            .map(|(id, action)| format!("{id}: {}", crate::connection::told(action))),
    );
    out
}

#[cfg(test)]
pub(crate) mod tests;
