//! Working a connection out: a bot in a clean chat says which service it needs, a wake of its own
//! finds out how that service is asked, its owner gets a form with the requests and a field for
//! the key, and the host tries the reads before it keeps any of it. See `docs/bots/new-bot.md` §8.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use codescope_bots_proto::{AskOption, AskStatus, CaseKind, CaseStatus, Priority};
use rusqlite::{Connection as Db, OptionalExtension, params};
use serde::Deserialize;
use serde_json::{Value, json};

use super::call::Why;
use super::{Connection, SignIn, call, page};
use crate::actions::{Action, Effect, Runner};
use crate::cases::{self, Asker, HostPurpose, NewAsk, NewCase};
use crate::character::{self, pretty};
use crate::config::Repo;
use crate::connectors::{self, Connector};
use crate::git::{Author, Files, Git};
use crate::instructions::{Facts, events, fenced};
use crate::origin::Origin;
use crate::proposals::{self, Draft};
use crate::publish::{Change, Edit, Refused};
use crate::reads::clip;
use crate::store::{self, ask_ref, case_ref, wake_ref};
use crate::time::{DAY, Millis, rfc3339};
use crate::tools::Caller;
use crate::written;

/// The tool a bot asks for a connection with.
pub const CONNECT: &str = "connect";
/// The tool that hands a connection in.
pub const PROPOSE: &str = "propose_connection";
/// The tool that says there is none.
pub const NONE: &str = "no_connection";
/// The tools of the wake that works one out, and of no other.
pub const TOOLS: [&str; 3] = [page::TOOL, PROPOSE, NONE];
/// What the form has as its action; no action of `actions.json` can be called that.
pub const ACTION: &str = "~connect";
/// The turns such a wake may take.
pub const TURNS: u32 = 80;

pub(super) const YES: &str = "A";
pub(super) const VALID: Millis = 30 * DAY;
const SERVICE_MAX: usize = 60;
const WANTS_MAX: usize = 600;
const HELP_MAX: usize = 300;
/// The most requests of one form: its owner reads them all.
const REQUESTS_MAX: usize = 20;
/// How many a bot may have worked out at once.
const AT_ONCE: i64 = 2;
/// How many reads the host tries at a time, and how long each may take.
const TRIES_MAX: usize = 6;
const TRY_WITHIN: Duration = Duration::from_secs(15);
const KEY_MAX: usize = 4_096;

/// A connection that is worked out, or was.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Working {
    /// Row id.
    pub id: i64,
    /// The case its wakes are on.
    pub case: i64,
    /// The chat that asked for it, where the form comes.
    pub chat: i64,
    /// The bot that gets it.
    pub bot: String,
    /// The service, in the bot's words.
    pub service: String,
    /// What is wanted there, in the bot's words.
    pub wants: String,
    /// Where it answers, when the owner said.
    pub address: Option<String>,
    /// `working`, `asked`, `connected` or `stopped`.
    pub status: String,
    /// The form.
    pub ask: Option<i64>,
    /// The connection as it was handed in last.
    pub fields: Option<String>,
    /// The hosts whose pages were read for it.
    pub sources: Vec<String>,
}

fn one(conn: &Db, column: &str, id: i64) -> Result<Option<Working>> {
    let sql = format!(
        "SELECT id, case_id, chat, bot, service, wants, address, status, ask_id, fields, sources
         FROM workings WHERE {column} = ?1"
    );
    let row = conn.query_row(&sql, [id], |row| {
        let sources: String = row.get(10)?;
        Ok(Working {
            id: row.get(0)?,
            case: row.get(1)?,
            chat: row.get(2)?,
            bot: row.get(3)?,
            service: row.get(4)?,
            wants: row.get(5)?,
            address: row.get(6)?,
            status: row.get(7)?,
            ask: row.get(8)?,
            fields: row.get(9)?,
            sources: sources.lines().map(str::to_string).collect(),
        })
    });
    Ok(row.optional()?)
}

/// What `case` works out, when that is what the case is for.
pub fn of_case(conn: &Db, case: i64) -> Result<Option<Working>> {
    one(conn, "case_id", case)
}

/// What the form `ask` is about.
pub fn of_ask(conn: &Db, ask: i64) -> Result<Option<Working>> {
    one(conn, "ask_id", ask)
}

/// Whether the form of `ask` still waits for its owner.
pub fn is_asked(conn: &Db, ask: i64) -> Result<bool> {
    Ok(of_ask(conn, ask)?.is_some_and(|working| working.status == "asked"))
}

/// The rows of what is still worked out, or waits for its owner.
pub fn open(conn: &Db) -> Result<BTreeSet<i64>> {
    let mut stmt =
        conn.prepare("SELECT id FROM workings WHERE status IN ('working', 'asked')")?;
    let rows = stmt.query_map([], |row| row.get(0))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn set(conn: &Db, id: i64, status: &str) -> Result<()> {
    conn.execute("UPDATE workings SET status = ?2 WHERE id = ?1", params![id, status])?;
    Ok(())
}

/// What `tools/list` says of [`CONNECT`].
pub fn connect_tool() -> Value {
    json!({
        "name": CONNECT,
        "description": "Have a service connected that the host has no connection with yet, such \
                        as a bookkeeping package. The host finds out by itself how that service \
                        is asked, and then shows your owner a form with what you may do there and \
                        a field for the key. You never see the key: do not ask for one. Works in \
                        a chat your owner started that holds nothing from outside.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "service": { "type": "string", "maxLength": SERVICE_MAX,
                             "description": "The service's own name, as your owner calls it. Ask \
                                             which one when you do not know." },
                "wants": { "type": "string", "maxLength": WANTS_MAX,
                           "description": "What you need to do there, in plain words: what you \
                                           look up and what you change. Nothing private: it is \
                                           used to search the web." },
                "address": { "type": "string", "maxLength": 300,
                             "description": "Where it runs, only when your owner runs it \
                                             themselves and said so, such as \
                                             https://books.example.org." }
            },
            "required": ["service", "wants"],
            "additionalProperties": false
        }
    })
}

/// The tools of the wake that works a connection out.
pub fn catalog() -> Value {
    json!([
        page::tool(),
        {
            "name": PROPOSE,
            "description": "Hand the connection in. The host checks it, says what is wrong with \
                            it, or shows it to the owner.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "name": { "type": "string", "maxLength": 24,
                              "description": "A short name in a-z, 0-9 and -, such as books." },
                    "connection": { "type": "object",
                                    "description": "As your instructions show it." },
                    "key_help": { "type": "string", "maxLength": HELP_MAX,
                                  "description": "Where in the service the key is made, and which \
                                                  rights it needs. One line." },
                    "try": { "type": "object",
                             "description": "By the name of a read: the input to try it with." }
                },
                "required": ["name", "connection"],
                "additionalProperties": false
            }
        },
        {
            "name": NONE,
            "description": "Say that this service can't be connected in this way.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "reason": { "type": "string", "enum": ["not_found", "no_api", "account",
                                                           "not_there", "only_files"],
                                "description": "not_found: no such service. no_api: it has no \
                                                API, or not for its customers. account: it takes \
                                                only a sign-in with an account (OAuth). \
                                                not_there: its API can't do what is wanted. \
                                                only_files: what is wanted needs files." }
                },
                "required": ["reason"],
                "additionalProperties": false
            }
        }
    ])
}

/// What a bot gives [`CONNECT`].
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Wanted {
    service: String,
    wants: String,
    #[serde(default)]
    address: Option<String>,
}

/// Has a wake of its own work out what `wanted` asks for, for the chat `caller` is in. `Err` says
/// why not, for the bot.
pub fn start(
    conn: &Db,
    caller: Caller,
    case: &cases::Case,
    wanted: &Wanted,
    now: Millis,
) -> Result<std::result::Result<String, String>> {
    if let Some(why) = character::not_clean(conn, case)? {
        return Ok(Err(format!(
            "A connection is asked for only in a chat your owner started that holds nothing from \
             outside, as it is worked out on the web, and {why}. Ask your owner to start a new \
             chat about it"
        )));
    }
    if let Err(why) = written::line(&wanted.service, "The service", SERVICE_MAX)
        .and_then(|()| written::message(&wanted.wants, "What is wanted", WANTS_MAX))
    {
        return Ok(Err(why));
    }
    let address = match wanted.address.as_deref().map(str::trim).filter(|a| !a.is_empty()) {
        Some(address) => match connectors::check_service_url("The address", address) {
            Ok(()) if !owner_wrote(conn, case.id, &Written::Host(as_written(address)))? => {
                return Ok(Err("Your owner has not written that address in this chat. Leave it \
                               out for a service on the internet; for one they run themselves, \
                               have them write its address here first"
                    .into()));
            }
            Ok(()) => Some(address.trim_end_matches('/').to_string()),
            Err(why) => return Ok(Err(format!("{why:#}"))),
        },
        None => None,
    };
    let open = "SELECT count(*) FROM workings WHERE status IN ('working', 'asked') AND ";
    let here: i64 =
        conn.query_row(&format!("{open} chat = ?1"), [case.id], |row| row.get(0))?;
    let all: i64 = conn.query_row(&format!("{open} bot = ?1"), [caller.bot], |row| row.get(0))?;
    if here > 0 || all >= AT_ONCE {
        return Ok(Err("The host is still at a connection you asked for before; one at a time in \
                       a chat"
            .into()));
    }
    let service = wanted.service.trim();
    let id: i64 =
        conn.query_row("SELECT coalesce(max(id), 0) + 1 FROM workings", [], |row| row.get(0))?;
    let subject = format!("connect:{id}");
    let on = cases::open(
        conn,
        &NewCase {
            bot: caller.bot,
            kind: CaseKind::Chat,
            title: &format!("Working out how to connect {service}"),
            priority: Priority::Normal,
            subject: &subject,
            follows: None,
        },
        now,
    )?;
    // All it is about to read is from outside.
    cases::taint(conn, on, now)?;
    conn.execute(
        "INSERT INTO workings (id, case_id, chat, bot, service, wants, address, status, at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'working', ?8)",
        params![id, on, case.id, caller.bot, service, wanted.wants.trim(), address, now],
    )?;
    let told = json!({ "service": service, "wants": wanted.wants.trim(), "address": address,
                       "for": case_ref(case.id) });
    tell(conn, on, caller.bot, &format!("{subject}:asked"), "connect.asked", told, now)?;
    Ok(Ok(format!(
        "The host is finding out on {} how {service} is asked. That takes some minutes, and it \
         is not yours to do. Your owner then gets a form here, and you wake when they have \
         answered it or when there is no way. Tell your owner that in a line, and that the key \
         goes only in that form; then go on with what else there is, or end.",
        case_ref(on)
    )))
}

/// How the owner may have written the host and the port of `address`.
fn as_written(address: &str) -> Vec<String> {
    let Ok(url) = reqwest::Url::parse(address) else { return Vec::new() };
    let host = url.host_str().unwrap_or_default();
    let known = format!("{host}:{}", url.port_or_known_default().unwrap_or_default());
    // Without a port it is the usual one, which the owner may have written too.
    if url.port().is_some() { vec![known] } else { vec![known, host.to_string()] }
}

/// What an owner may have written in a chat.
pub(super) enum Written {
    /// A server, in one of these ways, in lowercase.
    Host(Vec<String>),
    /// A mail address, in lowercase.
    Address(String),
    /// A name to sign in with, to the letter: to some servers `Ann` is not `ann`.
    Name(String),
}

impl Written {
    /// Whether `text` holds it as a whole, and not as a piece of something longer.
    fn is_in(&self, text: &str) -> bool {
        // Signs a name or an address may hold. `sales/ann` is one name, so a name with a slash
        // and something else behind it is to be written apart.
        const IN_NAMES: &str = ".+@!#$%&/=?^{|}~";
        // Those people put around one too. Inside a word they are part of it, as in `o'connor`.
        const AROUND: &str = "'`*";
        let one = |one: &String| vec![one.clone()];
        let (text, ways, before, after) = match self {
            Written::Host(ways) => (text.to_ascii_lowercase(), ways.clone(), ".+@", ".:"),
            Written::Address(at) => (text.to_ascii_lowercase(), one(at), IN_NAMES, ".:"),
            Written::Name(name) => (text.to_string(), one(name), IN_NAMES, ".:+!#$%&/=?^{|}~'`*"),
        };
        let host = matches!(self, Written::Host(_));
        let part = |c: char| c.is_alphanumeric() || c == '-' || c == '_';
        let whole = |(at, found): (usize, &str)| {
            let (until, rest) = (&text[..at], &text[at + found.len()..]);
            let around = |c: char| !host && AROUND.contains(c);
            let front = until.trim_end_matches(around).chars().next_back();
            // What stands before an @ is a name there, also when it looks like a server.
            let in_url = until.ends_with("://");
            let in_name = |c: char| {
                if in_url {
                    !c.is_whitespace() && !"/?#@".contains(c)
                } else {
                    c != '@' && (part(c) || IN_NAMES.contains(c) || AROUND.contains(c))
                }
            };
            let names = host && rest.trim_start_matches(in_name).starts_with('@');
            let mut rest = rest.chars();
            let (next, then) = (rest.next(), rest.next());
            !names
                && !front.is_some_and(|c| part(c) || before.contains(c))
                && !next.is_some_and(|c| {
                    part(c) || c == '@' || after.contains(c) && then.is_some_and(part)
                })
        };
        let mut ways = ways.iter().filter(|way| !way.is_empty());
        ways.any(|way| text.match_indices(way.as_str()).any(whole))
    }
}

/// Whether the owner wrote `what` on `case`. The host goes there also inside their network, and
/// what they type goes there, so it is not for a bot to say.
pub(super) fn owner_wrote(conn: &Db, case: i64, what: &Written) -> Result<bool> {
    let mut stmt = conn.prepare(
        "SELECT e.body, coalesce(json_extract(e.data, '$.answer.text'), '')
         FROM case_events ce JOIN events e ON e.id = ce.event_id
         WHERE ce.case_id = ?1 AND e.origin = 'owner'",
    )?;
    let said = stmt.query_map([case], |row| {
        Ok(format!("{}\n{}", row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    })?;
    for said in said {
        if what.is_in(&said?) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Puts a host event on `case`, and returns it.
fn note(
    conn: &Db,
    case: i64,
    id: &str,
    kind: &str,
    data: Value,
    now: Millis,
) -> Result<i64> {
    let subject = crate::router::codescope_subject(case);
    let event = crate::router::record_host_event(
        conn,
        id,
        kind,
        &subject,
        Origin::Machine,
        data.clone(),
        now,
    )?;
    let title = match kind {
        "connect.asked" => "A service to connect",
        "connect.tried" => "The connection did not work yet",
        "connect.failed" => "Not connected yet",
        _ => "No connection",
    };
    let body = data["why"].as_str().unwrap_or_default();
    cases::timeline(
        conn,
        case,
        "event",
        json!({ "event": event, "connector": "host", "kind": kind, "subject": subject,
                "title": title, "origin": "machine", "unmatched": false, "body": body }),
        now,
    )?;
    Ok(event)
}

/// Puts a host event on `case` and wakes its bot for it.
fn tell(
    conn: &Db,
    case: i64,
    bot: &str,
    id: &str,
    kind: &str,
    data: Value,
    now: Millis,
) -> Result<()> {
    let event = note(conn, case, id, kind, data, now)?;
    crate::wakes::enqueue(conn, case, bot, event, None, Priority::Normal, false, now)?;
    Ok(())
}

/// The owner answered form `ask` with a key, and `what` could not be connected, which `plain`
/// says in the host's own words. It stands in the chat, and the bot reads it at its next wake, so
/// that it knows when the owner asks; it wakes no one, as the form tells the owner already.
pub fn failed(conn: &Db, ask: i64, what: &str, plain: &str, now: Millis) -> Result<()> {
    let Some(case) = cases::ask_state(conn, ask)?.map(|ask| ask.case) else { return Ok(()) };
    let open = cases::get(conn, case)?.filter(|case| case.status != CaseStatus::Resolved);
    let Some(case) = open else { return Ok(()) };
    let before = format!("connect:{}:failed:", ask_ref(ask));
    let count =
        "SELECT count(*) FROM events WHERE connector = 'host' AND external_id GLOB ?1 || '*'";
    let tries: i64 = conn.query_row(count, [&before], |row| row.get(0))?;
    let why = format!("{what} could not be connected: {plain}. Nothing was kept.");
    let data = json!({ "service": what, "form": ask_ref(ask), "why": why });
    let id = format!("{before}{}", tries + 1);
    let event = note(conn, case.id, &id, "connect.failed", data, now)?;
    crate::wakes::attach_quietly(conn, case.id, &case.bot, event, None, Priority::Normal)
}

/// The instructions of a wake that works `working` out.
pub fn instructions(working: &Working, facts: &Facts, nonce: &str) -> String {
    let heading = |text: &str| format!("\n[host {nonce}: {text}]\n");
    let mut out = heading("working a connection out").trim_start().to_string();
    out.push_str(include_str!("working.md"));
    out.push_str(&heading("the service, and what is wanted there"));
    let mut wanted = format!("{}\n\n{}\n", working.service, working.wants);
    if let Some(address) = &working.address {
        wanted.push_str(&format!("\nThe owner runs it at {address}: `url` starts there.\n"));
    }
    out.push_str(&fenced(&wanted));
    if let Some(fields) = &working.fields {
        out.push_str(&heading("the connection as you handed it in last"));
        out.push_str(&fenced(&format!("{fields}\n")));
    }
    out.push_str(&events(facts, nonce));
    out
}

/// The line such a wake starts with.
pub fn wake_line(wake: i64, case: i64, nonce: &str) -> String {
    format!(
        "{} on case {}: work the connection out. Your system prompt says how, under the heading \
         \"[host {nonce}: working a connection out]\", and at its end what came in.",
        wake_ref(wake),
        case_ref(case)
    )
}

/// Keeps that a page of `host` was read for `working`.
pub fn read_from(conn: &Db, working: &Working, host: &str) -> Result<()> {
    // As it stands now: the wake may read several at once.
    let now = one(conn, "id", working.id)?.unwrap_or_else(|| working.clone());
    let mut sources = now.sources;
    if !sources.iter().any(|known| known == host) {
        sources.push(host.to_string());
        conn.execute(
            "UPDATE workings SET sources = ?2 WHERE id = ?1",
            params![working.id, sources.join("\n")],
        )?;
    }
    Ok(())
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Found {
    name: String,
    connection: Value,
    #[serde(default)]
    key_help: Option<String>,
    #[serde(default, rename = "try")]
    tries: BTreeMap<String, Value>,
}

/// Puts the connection in `arguments` before the owner, as a form in the chat that asked for it.
/// `secrets` are the names the secret store holds. `Err` says what is wrong, for the wake.
pub fn propose(
    conn: &Db,
    repo: &Repo,
    working: &Working,
    arguments: &Value,
    secrets: &BTreeSet<String>,
    now: Millis,
) -> Result<std::result::Result<String, String>> {
    if working.status == "connected" || working.status == "stopped" {
        return Ok(Err("This is no longer wanted; end the wake".into()));
    }
    let found: Found = match serde_json::from_value(arguments.clone()) {
        Ok(found) => found,
        Err(error) => return Ok(Err(format!("{PROPOSE} could not read its arguments: {error}"))),
    };
    if working.ask.map(|ask| proposals::is_applying(conn, ask)).transpose()? == Some(true) {
        return Ok(Err("The owner just approved the one before; end the wake".into()));
    }
    let body = match draw_up(repo, working, &found, secrets, now) {
        Ok(body) => body,
        Err(why) => return Ok(Err(why)),
    };
    // Its words are the host's and the bot's own: the bot reads the ask, and no page reaches it.
    let question = match working.fields {
        None => format!("Connect {}?", working.service),
        Some(_) => format!("Connect {}? Something in it changed.", working.service),
    };
    let form =
        Form { chat: working.chat, action: ACTION, question: &question, before: working.ask };
    let ask = match put(conn, repo, &form, body, now)? {
        Ok(ask) => ask,
        Err(why) => return Ok(Err(why)),
    };
    conn.execute(
        "UPDATE workings SET status = 'asked', ask_id = ?2, fields = ?3 WHERE id = ?1",
        params![working.id, ask, serde_json::to_string_pretty(arguments)?],
    )?;
    Ok(Ok(format!("The owner sees it as {}. You are done: end the wake here.", ask_ref(ask))))
}

/// A form that connects something, before its owner.
pub(super) struct Form<'a> {
    /// The case it comes on.
    pub chat: i64,
    pub action: &'a str,
    pub question: &'a str,
    /// The ask whose place it takes.
    pub before: Option<i64>,
}

/// Puts `form` before the owner, with `body` as its proposal, once the repository with what that
/// writes loads. `Err` says why that does not.
pub(super) fn put(
    conn: &Db,
    repo: &Repo,
    form: &Form,
    body: Value,
    now: Millis,
) -> Result<std::result::Result<i64, String>> {
    let git = Git::new(&repo.root);
    let head = git.head()?;
    let files = match files(&git, &head, &body)? {
        Ok(files) => files,
        Err(refused) => return Ok(Err(refused.why)),
    };
    let checker = Author { name: "codescope-bots", email: "check@codescope-bots.invalid" };
    let commit = git.commit_files(&head, &files, checker, "check\n", now)?;
    if let Err(error) = Repo::at(&git, &commit) {
        return Ok(Err(clip(&format!("{error:#}"), 500)));
    }
    if let Some(before) = form.before
        && cases::ask_state(conn, before)?.is_some_and(|ask| ask.status == AskStatus::Open)
    {
        cases::withdraw_ask(conn, before, crate::config::HOST, now)?;
    }
    let option = |key: &str, label: &str| AskOption {
        key: key.into(),
        label: label.into(),
        detail: String::new(),
        recommended: false,
    };
    let ask = cases::open_ask(
        conn,
        &NewAsk {
            case: form.chat,
            asker: Asker::Host(HostPurpose::Connect),
            question: form.question,
            options: vec![option(YES, "Connect"), option("B", "Not yet")],
            expires_at: None,
            on_expiry: None,
        },
        now,
    )?;
    let draft = Draft {
        hash: proposals::hash(&body),
        body,
        effect: Effect::Change,
        valid_until: now + VALID,
    };
    proposals::insert(conn, ask, form.action, &draft, now)?;
    Ok(Ok(ask))
}

/// A secret's name, `name` or that with a number, that the store, the host and the connectors of
/// `repo` leave free.
pub(super) fn free_secret(repo: &Repo, secrets: &BTreeSet<String>, name: &str) -> Option<String> {
    let taken = |secret: &String| {
        let named = repo.connectors.values().flat_map(Connector::secrets);
        let known = secrets.contains(secret) || connectors::is_hosts_own(secret);
        known || named.into_iter().any(|known| known == secret)
    };
    let mut names = (1..100).map(|n| match n {
        1 => name.to_string(),
        n => format!("{name}-{n}"),
    });
    names.find(|secret| !taken(secret))
}

/// The form's body: what its ask shows, and what approving it writes.
fn draw_up(
    repo: &Repo,
    working: &Working,
    found: &Found,
    secrets: &BTreeSet<String>,
    now: Millis,
) -> std::result::Result<Value, String> {
    let bot = repo.bots.get(&working.bot).ok_or("The bot is gone; end the wake")?;
    let name = found.name.trim();
    if !connectors::is_name(name) || name.len() > 24 {
        return Err(format!("{:?} is no name: a-z, 0-9 and -, a letter first", clip(name, 40)));
    }
    if repo.connectors.contains_key(name) {
        return Err(format!("There is a connector {name} already; take another name"));
    }
    if let Some(help) = &found.key_help {
        written::line(help, "key_help", HELP_MAX)?;
    }
    let mut connection = found.connection.clone();
    let fields = connection.as_object_mut().ok_or("connection is an object")?;
    for own in ["type", "worked_out"] {
        fields.remove(own);
    }
    // What the owner's bot called it, so no page names it.
    fields.insert("title".into(), json!(working.service));
    fields.insert("worked_out".into(), json!(true));
    if fields.get("sign_in").is_some_and(Value::is_null) {
        fields.remove("sign_in");
    }
    if let Some(sign_in) = fields.get_mut("sign_in") {
        let sign_in = sign_in.as_object_mut().ok_or("sign_in is an object with its kind")?;
        if sign_in.contains_key("key") {
            return Err("sign_in holds no key: the owner types it".into());
        }
        let secret = free_secret(repo, secrets, &format!("{name}-key"));
        let secret = secret.ok_or("Take another name")?;
        sign_in.insert("key".into(), json!({ "secret": secret }));
    }
    for (request, asked) in fields.get("requests").and_then(Value::as_object).into_iter().flatten()
    {
        for owners in ["policy", "auto_when_tainted", "outside"] {
            if asked.get(owners).is_some() {
                return Err(format!("request {request}: {owners} is for the owner to say"));
            }
        }
    }
    let parsed: Connection = serde_json::from_value(connection.clone())
        .map_err(|error| format!("connection does not read: {error}"))?;
    connectors::check_connection(name, &parsed).map_err(|why| format!("{why:#}"))?;
    if parsed.requests.len() > REQUESTS_MAX {
        return Err(format!("{REQUESTS_MAX} requests at most: list only what is wanted"));
    }
    if let Some(address) = &working.address {
        let at = |text: &str| reqwest::Url::parse(text).ok().map(|url| url.origin());
        if at(address) != at(&parsed.url) {
            return Err(format!("The owner runs it at {address}, so url starts there"));
        }
    }
    let actions = actions_of(name, &parsed);
    for (read, input) in &found.tries {
        let action = actions.iter().find(|action| action.id == format!("{name}.{read}"));
        let action = action.filter(|action| action.effect == Effect::Read);
        let action = action.ok_or_else(|| format!("try names {read:?}, which is no read"))?;
        action.resolve(input).map_err(|why| format!("try, {read}: {why}"))?;
    }
    let mut requests: Vec<Value> = actions.iter().map(shown).collect();
    for request in &mut requests {
        let read = request["id"].as_str().and_then(|id| id.rsplit('.').next());
        if let Some(input) = read.and_then(|read| found.tries.get(read)) {
            request["tried_with"] = input.clone();
        }
    }
    let key = match &parsed.sign_in {
        Some(sign_in) => json!({ "goes": goes(sign_in),
                                 "help": found.key_help.as_deref().unwrap_or_default().trim() }),
        None => Value::Null,
    };
    Ok(json!({
        "option": YES, "action": ACTION, "effect": Effect::Change, "bot": bot.id,
        "bot_name": bot.config.name, "name": name, "title": working.service, "url": parsed.url,
        "headers": parsed.headers, "requests": requests, "key": key, "sources": working.sources,
        "again": working.fields.is_some(), "connection": connection, "tries": found.tries,
        "commits": { "bots": repo.commit }, "valid_until": rfc3339(now + VALID),
    }))
}

/// Where the key goes in a request, as the form says it.
fn goes(sign_in: &SignIn) -> String {
    match sign_in {
        SignIn::Bearer { .. } => "Authorization: Bearer <key>".into(),
        SignIn::Header { name, prefix, .. } => format!("{name}: {prefix}<key>"),
        SignIn::Basic { user: Some(user), .. } => format!("user {user}, with the key as password"),
        SignIn::Basic { user: None, .. } => "the key is user:password".into(),
        SignIn::Query { name, .. } => format!("?{}=<key>", in_query(name)),
    }
}

fn actions_of(name: &str, connection: &Connection) -> Vec<Action> {
    let one = BTreeMap::from([(name.to_string(), Connector::Api(connection.clone()))]);
    let reads = super::reads(&one).into_values();
    reads.chain(super::changes(&one)).collect()
}

/// A request as the form shows it: all of it, so nothing of what it does stays hidden.
fn shown(action: &Action) -> Value {
    let Runner::Api { request, .. } = &action.runner else { return Value::Null };
    let query: Vec<String> = request
        .query
        .iter()
        .map(|(name, value)| format!("{}={}", in_query(name), in_query(value)))
        .collect();
    let query = if query.is_empty() { String::new() } else { format!("?{}", query.join("&")) };
    let mut shown = json!({
        "id": action.id, "what": request.what, "effect": action.effect,
        "asks": format!("{} {}{query}", json!(request.method).as_str().unwrap_or_default(),
                        request.path),
        "input": action.takes(),
    });
    if let Some(body) = &request.body {
        shown["body"] = body.clone();
        shown["form"] = json!(request.form);
    }
    if !request.same.is_empty() {
        shown["same"] = json!(request.same);
    }
    shown
}

/// `text` as a query shows it: what would read as another part of the address is escaped, as it is
/// when it is sent.
fn in_query(text: &str) -> String {
    let mut shown = String::new();
    for c in text.chars() {
        if matches!(c, '&' | '=' | '#' | '%' | '+' | '?' | ' ') {
            shown.push_str(&format!("%{:02X}", u32::from(c)));
        } else {
            shown.push(c);
        }
    }
    shown
}

/// Whether `value` names the secret `secret` somewhere.
fn names_secret(value: &Value, secret: &str) -> bool {
    match value {
        Value::Object(fields) => fields.iter().any(|(key, value)| {
            key == "secret" && value == secret || names_secret(value, secret)
        }),
        Value::Array(all) => all.iter().any(|value| names_secret(value, secret)),
        _ => false,
    }
}

/// The files that connect what `body` holds and give its bot all of it; none when they say so
/// already, as after a restart of the host halfway.
fn files(git: &Git, head: &str, body: &Value) -> Result<std::result::Result<Files, Refused>> {
    let text = |key: &str| body[key].as_str().unwrap_or_default();
    let (name, bot) = (text("name"), text("bot"));
    let path = format!("bots/{bot}/bot.json");
    let Some(config) = git.read(head, &path)? else {
        return Ok(Err(Refused::new(character::OUTDATED, "The bot is gone; nothing was changed.")));
    };
    let all = git.read(head, "connectors.json")?.unwrap_or_else(|| "{}\n".into());
    let known: Value = serde_json::from_str(&all).context("connectors.json")?;
    let mut connection = body["connection"].clone();
    if connection["type"].is_null() {
        connection["type"] = json!("api");
    }
    let mut config: Value = serde_json::from_str(&config)?;
    let had = config.clone();
    for request in body["requests"].as_array().into_iter().flatten() {
        let list = if request["effect"] == "read" { "/reach/reads" } else { "/actions" };
        character::give(&mut config, list, &request["id"]);
    }
    for action in body["gives"].as_array().into_iter().flatten() {
        character::give(&mut config, "/actions", action);
    }
    if let Some(there) = known.get(name) {
        if *there == connection && config == had {
            return Ok(Ok(Vec::new()));
        }
        let why = format!("There is a connector {name} by now, so nothing was changed.");
        return Ok(Err(Refused::new(character::OUTDATED, why)));
    }
    let same = |there: &Value| {
        let of = |it: &Value, at: &str| {
            it.pointer(at).and_then(Value::as_str).map(str::to_ascii_lowercase)
        };
        there["type"] == "mail"
            && ["/user", "/imap/host"].iter().all(|at| of(there, at) == of(&connection, at))
    };
    let twice = known.as_object().into_iter().flatten().find(|(_, there)| same(there));
    if let Some((there, _)) = twice.filter(|_| connection["type"] == "mail") {
        let why = format!("That mailbox is connected as {there} by now, so nothing was changed.");
        return Ok(Err(Refused::new(character::OUTDATED, why)));
    }
    let secret = connection["sign_in"]["key"]["secret"].as_str();
    let secret = secret.or(connection["password"]["secret"].as_str());
    if let Some(secret) = secret.filter(|secret| names_secret(&known, secret)) {
        // The key would go to that one too.
        let why = format!("Another connector reads the secret {secret} by now, so nothing was \
                           changed.");
        return Ok(Err(Refused::new(character::OUTDATED, why)));
    }
    // Put in as text, so the rest of the owner's file stays as they wrote it.
    let entry = pretty(&connection)?.trim_end().replace('\n', "\n  ");
    let start = all.trim_end().strip_suffix('}').context("connectors.json is no object")?;
    let start = start.trim_end();
    let comma = if known.as_object().is_some_and(|all| all.is_empty()) { "" } else { "," };
    let all = format!("{start}{comma}\n  {}: {entry}\n}}\n", json!(name));
    Ok(Ok(vec![("connectors.json".into(), Some(all)), (path, Some(pretty(&config)?))]))
}

/// The commit that connects what form `proposal` holds, as `device` approved it.
pub fn change(body: Value, proposal: &str, device: &str) -> Change {
    let text = |key: &str| body[key].as_str().unwrap_or_default().to_string();
    let bot = (text("bot_name"), text("bot"));
    let message = format!(
        "bot({}): connect {}\n\nAccepted-By: {device}\nProposal: {proposal}\n",
        bot.1,
        text("name")
    );
    Arc::new(move |git: &Git, head: &str| {
        Ok(files(git, head, &body)?.map(|files| Edit {
            files,
            bot: bot.clone(),
            message: message.clone(),
        }))
    })
}

/// The key as the owner typed it, without the space around it; `Err` says why it is none.
pub fn checked_key(typed: &str) -> std::result::Result<String, String> {
    let key = typed.trim();
    let plain = key.chars().all(|c| c == ' ' || c.is_ascii_graphic());
    if key.is_empty() || key.len() > KEY_MAX || !plain {
        return Err("That is no key: it is one line of letters, digits and signs.".into());
    }
    Ok(key.to_string())
}

/// What a form connects, read back from its `body`.
pub fn connection_of(body: &Value) -> Result<Connection> {
    Ok(serde_json::from_value(body["connection"].clone())?)
}

/// How trying the reads came out.
#[derive(Debug, PartialEq)]
pub enum Tried {
    /// Those that could be tried work; how many that were.
    Works(usize),
    /// The service does not take the key, or not for these reads.
    KeyRefused(Why),
    /// It gave no answer.
    Silent(Why),
    /// It answered that something in the connection is wrong: each read with what came.
    Wrong(Value),
}

/// Tries the reads of `body` that need no input, or come with one to try, with `key`.
pub async fn try_reads(body: &Value, connection: &Connection, key: Option<&str>) -> Tried {
    let name = body["name"].as_str().unwrap_or_default();
    let mut to_try = Vec::new();
    for action in actions_of(name, connection) {
        let Runner::Api { request, .. } = &action.runner else { continue };
        let read = action.id.rsplit('.').next().unwrap_or_default().to_string();
        let input = match body["tries"].get(&read) {
            Some(input) => input.clone(),
            None if request.needs_nothing() => json!({}),
            None => continue,
        };
        let filled = action.resolve(&input).ok().and_then(|resolved| resolved.request);
        if let Some(filled) = filled.filter(|_| action.effect == Effect::Read) {
            to_try.push((read, filled));
        }
    }
    let mut to_try = to_try.into_iter();
    let mut all = tokio::task::JoinSet::new();
    let next = |all: &mut tokio::task::JoinSet<_>, (read, filled): (String, super::Filled)| {
        let (connection, key) = (connection.clone(), key.map(str::to_string));
        all.spawn(async move {
            (read, call::probe(&connection, &filled, key.as_deref(), TRY_WITHIN).await)
        });
    };
    for one in to_try.by_ref().take(TRIES_MAX) {
        next(&mut all, one);
    }
    let (mut works, mut silent, mut refused) = (0, None, None);
    let mut wrong: BTreeMap<String, String> = BTreeMap::new();
    while let Some(one) = all.join_next().await {
        match one {
            Ok((_, call::Probe::Works)) => works += 1,
            Ok((read, call::Probe::KeyRefused(why))) => {
                wrong.insert(read, why.full.clone());
                refused = Some(why);
            }
            Ok((_, call::Probe::Silent(why))) => silent = Some(why),
            Ok((read, call::Probe::Wrong(why))) => {
                wrong.insert(read, why);
            }
            Err(error) => {
                let plain = "the host could not make the request".into();
                silent = Some(Why { full: error.to_string(), plain });
            }
        }
        // A service that gives no answer is not asked the rest.
        if silent.is_none()
            && let Some(one) = to_try.next()
        {
            next(&mut all, one);
        }
    }
    match (refused, silent) {
        // A key that one read takes is a key: the others are wrong, or it lacks a right.
        (Some(why), _) if works == 0 => Tried::KeyRefused(why),
        (_, Some(why)) => Tried::Silent(why),
        _ if !wrong.is_empty() => Tried::Wrong(json!(wrong)),
        _ => Tried::Works(works),
    }
}

/// What the bot is told of its new connection: names only, as the rest came from outside.
pub fn told(body: &Value, proposal: &str, tried: usize) -> Value {
    let requests = || body["requests"].as_array().into_iter().flatten();
    let named = |read: bool| -> Vec<&Value> {
        requests().filter(|r| (r["effect"] == "read") == read).map(|r| &r["id"]).collect()
    };
    json!({ "approved": proposal, "connected": body["name"], "reads": named(true),
            "actions": named(false), "reads_tried": tried })
}

/// The connection of form `ask` is there.
pub fn connected(conn: &Db, ask: i64, now: Millis) -> Result<()> {
    if let Some(working) = of_ask(conn, ask)? {
        set(conn, working.id, "connected")?;
        cases::resolve(conn, working.case, crate::config::HOST, now)?;
    }
    Ok(())
}

/// The reads of form `ask` did not work: the wake that found them looks again, with `tried`.
pub fn mend(conn: &Db, ask: i64, tried: &Value, now: Millis) -> Result<()> {
    if let Some(working) = of_ask(conn, ask)?.filter(|w| w.status == "asked") {
        set(conn, working.id, "working")?;
        let data = json!({ "tried": tried, "why": "The owner gave the key, and these reads did \
                           not work. Mend the connection and hand it in again." });
        let id = format!("connect:{}:tried:{}", working.id, ask_ref(ask));
        tell(conn, working.case, &working.bot, &id, "connect.tried", data, now)?;
    }
    Ok(())
}

/// The owner answered form `ask` without connecting.
pub fn declined(conn: &Db, ask: i64, now: Millis) -> Result<()> {
    if let Some(working) = of_ask(conn, ask)?.filter(|w| w.status == "asked") {
        set(conn, working.id, "stopped")?;
        cases::resolve(conn, working.case, crate::config::HOST, now)?;
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NoWay {
    reason: String,
}

/// The wake says that `working` can't be connected. `Err` says what is wrong with its call.
pub fn none(
    conn: &Db,
    working: &Working,
    arguments: &Value,
    now: Millis,
) -> Result<std::result::Result<String, String>> {
    let asked: NoWay = match serde_json::from_value(arguments.clone()) {
        Ok(asked) => asked,
        Err(error) => return Ok(Err(format!("{NONE} could not read its arguments: {error}"))),
    };
    // The chat hears the host's sentence, never the wake's own words.
    let why = match asked.reason.as_str() {
        "not_found" => "the host found no service of that name",
        "no_api" => "it has no API that its customers can use",
        "account" => "it takes only a sign-in with an account, which the host can't do yet",
        "not_there" => "its API can't do what is wanted",
        "only_files" => "what is wanted needs files, which the host can't send yet",
        other => return Ok(Err(format!("There is no reason {:?}", clip(other, 40)))),
    };
    if working.status != "working" {
        return Ok(Err("It is no longer being worked out; end the wake".into()));
    }
    stop(conn, working, why, now)?;
    Ok(Ok("The bot is told. You are done: end the wake here.".into()))
}

fn stop(conn: &Db, working: &Working, why: &str, now: Millis) -> Result<()> {
    set(conn, working.id, "stopped")?;
    let chat = cases::get(conn, working.chat)?;
    if chat.is_some_and(|chat| chat.status != CaseStatus::Resolved) {
        let why = format!("{} is not connected: {why}.", working.service);
        let data = json!({ "service": working.service, "why": why });
        let id = format!("connect:{}:none", working.id);
        tell(conn, working.chat, &working.bot, &id, "connect.none", data, now)?;
    }
    Ok(())
}

/// A wake on `case` ended for good: one that handed nothing in and gave no reason found nothing.
pub fn ended(conn: &Db, case: i64, now: Millis) -> Result<()> {
    let Some(working) = of_case(conn, case)? else { return Ok(()) };
    let waiting = "SELECT 1 FROM case_events WHERE case_id = ?1 AND wake_id IS NULL
                   LIMIT 1";
    let waiting = store::optional_i64(conn, waiting, [case])?.is_some();
    if working.status == "working" && !waiting {
        stop(conn, &working, "the host could not find out how", now)?;
    }
    let working = of_case(conn, case)?;
    if working.is_some_and(|working| working.status == "stopped") {
        cases::resolve(conn, case, crate::config::HOST, now)?;
    }
    Ok(())
}

/// The owner dropped the queued wake of `case`: what it would have worked out stops, also with
/// its events still waiting.
pub fn given_up(conn: &Db, case: i64, now: Millis) -> Result<()> {
    if let Some(working) = of_case(conn, case)?.filter(|w| w.status == "working") {
        stop(conn, &working, "you dropped the work on it", now)?;
        cases::resolve(conn, case, crate::config::HOST, now)?;
    }
    Ok(())
}

/// `case` is closed: what was worked out on it, or for it, stops.
pub fn closed(conn: &Db, case: i64, now: Millis) -> Result<()> {
    let open = |working: &Working| matches!(working.status.as_str(), "working" | "asked");
    if let Some(working) = of_case(conn, case)?.filter(open) {
        // Its form goes too: nothing could mend what does not work.
        if let Some(ask) = working.ask
            && cases::ask_state(conn, ask)?.is_some_and(|ask| ask.status == AskStatus::Open)
        {
            cases::withdraw_ask(conn, ask, crate::config::HOST, now)?;
        }
        stop(conn, &working, "its case was closed", now)?;
    }
    let mut stmt = conn.prepare(
        "SELECT id, case_id FROM workings WHERE chat = ?1 AND status IN ('working', 'asked')",
    )?;
    let open = stmt.query_map([case], |row| Ok((row.get(0)?, row.get(1)?)))?;
    let open = open.collect::<rusqlite::Result<Vec<(i64, i64)>>>()?;
    for (id, on) in open {
        set(conn, id, "stopped")?;
        cases::resolve(conn, on, crate::config::HOST, now)?;
    }
    Ok(())
}

#[cfg(test)]
#[path = "working_tests.rs"]
mod tests;
