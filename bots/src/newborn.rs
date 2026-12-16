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
use crate::git::Git;
use crate::publish::{Change, Refused};
use crate::store;
use crate::time::Millis;
use crate::{cases, wakes, written};

const INTERVIEW: &str = include_str!("interview.md");
const NAME_MAX: usize = 40;
const ID_MAX: usize = 32;
/// The most lines the interview lists of what the host has, of each kind.
const LISTED: usize = 50;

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

/// The id a bot called `name` gets. One that was removed left its cases under its id, so a bot
/// of the same name takes another; the name of a bot that is there gives that bot's id.
pub fn id_for(conn: &Connection, repo: &Repo, name: &str) -> Result<String> {
    let base = slug(name);
    let mut id = base.clone();
    for n in 2.. {
        let free = is_bot_id(&id)
            && (repo.bots.contains_key(&id)
                || store::optional_i64(conn, "SELECT 1 FROM cases WHERE bot = ?1 LIMIT 1", [&id])?
                    .is_none());
        if free {
            break;
        }
        let end = format!("-{n}");
        let keep = base.len().min(ID_MAX - end.len());
        id = format!("{}{end}", base[..keep].trim_end_matches('-'));
    }
    Ok(id)
}

/// The commit that makes the bot `id`, called `name`, as `device` asked with `request`. Asked
/// again with the same request, it finds the bot there and changes nothing.
pub fn make(id: &str, name: &str, device: &str, request: &str) -> Change {
    let asked = format!("Request: {request}");
    let message = format!("bot({id}): new bot\n\nAccepted-By: {device}\n{asked}\n");
    let (folder, shown) = (id.to_string(), name.to_string());
    Change {
        build: Arc::new(move |git: &Git, head: &str| {
            let path = format!("bots/{folder}");
            if !git.files(head, &path)?.is_empty() {
                let ours = git.find(&asked)?.is_some();
                return Ok(if ours { Ok(Vec::new()) } else { Err(there_already(&shown)) });
            }
            let Some(host) = git.read(head, "host.json")? else {
                return Ok(Err(Refused::new("repo_refused", "The bots repo has no host.json.")));
            };
            let config = json!({
                "name": shown, "purpose": PURPOSE, "backend": { "agent": backend(&host) },
            });
            let text = format!("{}\n", serde_json::to_string_pretty(&config)?);
            Ok(Ok(vec![(format!("{path}/bot.json"), Some(text))]))
        }),
        bot: (name.to_string(), id.to_string()),
        message,
    }
}

fn there_already(name: &str) -> Refused {
    Refused::new("bot_exists", format!("There is a bot called {name} already."))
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
    let folder = format!("bots/{id}");
    Change {
        build: Arc::new(move |git: &Git, head: &str| {
            Ok(Ok(git.files(head, &folder)?.into_iter().map(|path| (path, None)).collect()))
        }),
        bot: (name.to_string(), id.to_string()),
        message: format!("bot({id}): removed\n\nAccepted-By: {device}\n"),
    }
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

/// What a bot without a soul is told in a chat with its owner: how to find out what it is for,
/// and what this host has.
pub fn interview(repo: &Repo) -> String {
    let mut out = INTERVIEW.to_string();
    let mut list = |what: &str, all: Vec<String>| {
        out.push_str(&format!("\n{what}:\n"));
        if all.is_empty() {
            out.push_str("- none\n");
        }
        for line in all.iter().take(LISTED) {
            out.push_str(&format!("- {line}\n"));
        }
    };
    let others = repo.bots.values().filter(|bot| bot.soul);
    list(
        "Your owner's other bots",
        others.map(|bot| format!("{}: {}", bot.config.name, bot.config.purpose)).collect(),
    );
    list(
        "Services that are connected and can wake a bot",
        repo.connectors.iter().map(|(name, what)| format!("{name} ({})", what.kind())).collect(),
    );
    list(
        "Read commands a bot can be given",
        repo.reads.iter().map(|(id, read)| format!("{id}: {}", read.display())).collect(),
    );
    list(
        "Actions a bot can be given",
        repo.actions.iter().map(|(id, action)| format!("{id}: {}", action.summary())).collect(),
    );
    out
}

#[cfg(test)]
mod tests;
