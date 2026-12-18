//! What a bot proposes to be: its soul, its skills, when it wakes, and the rights it asks for. It
//! gives fields and the host writes the files; its owner ticks each right, and what they approve is
//! committed byte for byte. See `docs/bots/new-bot.md` §3 to §5.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use anyhow::{Context, Result};
use codescope_bots_proto::{AskOption, CaseKind, Priority};
use rusqlite::{Connection, OptionalExtension};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::actions::Effect;
use crate::cases::{self, Asker, Case, NewAsk};
use crate::config::{Bot, Repo};
use crate::cron::When;
use crate::git::{Author, Files, Git};
use crate::instructions::skill_description;
use crate::proposals::{self, Draft};
use crate::publish::{Change, Edit, Refused};
use crate::reads::{clip, is_host_pattern};
use crate::store::{self, ask_ref};
use crate::time::{DAY, Millis, rfc3339};
use crate::tools::Caller;
use crate::written;

/// The host tool a bot proposes itself with.
pub const TOOL: &str = "propose_self";
/// What such a proposal has as its action; no action of `actions.json` can be called that.
pub const ACTION: &str = "~self";
/// The refusal's code when a file the proposal rests on changed since it was made.
pub const OUTDATED: &str = "proposal_outdated";

/// The option that approves it.
const YES: &str = "A";
/// How long it may be approved: what it rests on is checked again then.
const VALID: Millis = 30 * DAY;
const SUMMARY_MAX: usize = 200;
/// The most characters of the line on what a bot is for.
pub(crate) const PURPOSE_MAX: usize = 120;
const SOUL_LINES: usize = 200;
const SOUL_MAX: usize = 12_000;
const SKILLS_MAX: usize = 10;
/// The most characters the skills of one proposal hold together: its ask shows them all.
const SKILLS_TEXT: usize = 40_000;
const WATCHES_MAX: usize = 10;
const PROMPT_MAX: usize = 1_000;
const CRON_MAX: usize = 100;
const RIGHTS_MAX: usize = 30;
const NOT_POSSIBLE_MAX: usize = 5;
/// The most wakes all of a bot's schedules may come to on any one day.
const WAKES_A_DAY: usize = 24;
/// Where counting a schedule's runs in 30 days stops: one every ten minutes.
const MONTH_MAX: usize = 30 * 24 * 6;
/// The files the host's catalogs are in, with the kinds of right that rest on each.
const CATALOGS: [(&str, &str); 3] =
    [("reads.json", "read"), ("actions.json", "action"), ("connectors.json", "event")];

/// The tool as MCP lists it.
pub fn tool() -> Value {
    let names = |what: &str| {
        json!({ "type": "array", "maxItems": RIGHTS_MAX, "items": { "type": "string" },
                "description": what })
    };
    json!({
        "name": TOOL,
        "description": "Propose who you are, or a change of it, to your owner: what you are for, \
            your soul, your skills, when you wake and what you would like to reach. They tick \
            each right they give you, and the host writes the files. Only in a chat your owner \
            started, before you ran a read command or saw outside text in it. Leave out what \
            stays as it is. Asking ends the wake; the answer wakes you.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "summary": { "type": "string", "maxLength": SUMMARY_MAX,
                             "description": "One line for your owner, in their language: who you \
                                 will be, or what changes." },
                "purpose": { "type": "string", "maxLength": PURPOSE_MAX,
                             "description": "One line: what you are for." },
                "soul": { "type": "string", "maxLength": SOUL_MAX,
                          "description": "Your whole SOUL.md, in Markdown, 200 lines at most: \
                              what you are for, how you work, a section \"## Never\", and how you \
                              talk to your owner. Leave out your times and your rights. When \
                              something in it is no longer so, give it again." },
                "skills": { "type": "array", "maxItems": SKILLS_MAX, "items": {
                    "type": "object",
                    "properties": {
                        "name": { "type": "string", "pattern": "^[a-z0-9-]{1,40}$" },
                        "text": { "type": "string", "maxLength": SOUL_MAX,
                                  "description": "The whole SKILL.md; its first line says when to \
                                      use it." }
                    },
                    "required": ["name", "text"], "additionalProperties": false
                }, "description": "New skills, and skills to replace." },
                "watches": { "type": "array", "maxItems": WATCHES_MAX, "items": {
                    "type": "object",
                    "properties": {
                        "id": { "type": "string", "pattern": "^[a-z0-9-]{1,40}$" },
                        "cron": { "type": "string",
                                  "description": "minute hour day month weekday, once an hour at \
                                      most. Either this or connector." },
                        "tz": { "type": "string", "description": "Such as Europe/Amsterdam." },
                        "connector": { "type": "string",
                                       "description": "The connector whose events wake you. That \
                                           is a right your owner ticks." },
                        "event": { "type": "string",
                                   "description": "One kind of its events; every kind without." },
                        "open_cases_only": { "type": "boolean",
                                             "description": "Such an event only joins a case you \
                                                 have open, and starts none." },
                        "prompt": { "type": "string", "maxLength": PROMPT_MAX,
                                    "description": "What you do when it wakes you." }
                    },
                    "required": ["id", "prompt"], "additionalProperties": false
                }, "description": "New times or events that wake you, and ones to replace." },
                "reads": names("Reads you would like, by their ids: read commands, and reads of \
                                a connected service. A change may need a read to go before it, \
                                such as one that finds an id."),
                "servers": names("Servers your read commands may go to over SSH, by name; * may \
                                  stand in the first label."),
                "web": names("Web hosts your read commands may ask, by name; * may stand in the \
                              first label."),
                "actions": names("Actions you would like, by their ids."),
                "bots": names("Your owner's other bots you would like to ask things, by their \
                               ids."),
                "code": names("Repositories whose source code you would like to read, by the \
                               names your instructions list."),
                "drop": names("What you give up: read:<id>, server:<name>, web:<name>, \
                               action:<id>, bot:<id>, code:<repository>, watch:<id> or \
                               skill:<name>."),
                "not_possible": { "type": "array", "maxItems": NOT_POSSIBLE_MAX,
                                  "items": { "type": "string", "maxLength": SUMMARY_MAX },
                                  "description": "What your owner wants and the host has no way \
                                      to do yet, a line each." }
            },
            "required": ["summary"],
            "additionalProperties": false
        }
    })
}

/// What a bot gives [`TOOL`].
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Asked {
    summary: String,
    #[serde(default)]
    purpose: Option<String>,
    #[serde(default)]
    soul: Option<String>,
    #[serde(default)]
    skills: Vec<SkillAsked>,
    #[serde(default)]
    watches: Vec<WatchAsked>,
    #[serde(default)]
    reads: Vec<String>,
    #[serde(default)]
    servers: Vec<String>,
    #[serde(default)]
    web: Vec<String>,
    #[serde(default)]
    actions: Vec<String>,
    #[serde(default)]
    bots: Vec<String>,
    #[serde(default)]
    code: Vec<String>,
    #[serde(default)]
    drop: Vec<String>,
    #[serde(default)]
    not_possible: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SkillAsked {
    name: String,
    text: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct WatchAsked {
    id: String,
    prompt: String,
    #[serde(default)]
    cron: Option<String>,
    #[serde(default)]
    tz: Option<String>,
    #[serde(default)]
    connector: Option<String>,
    #[serde(default)]
    event: Option<String>,
    #[serde(default)]
    open_cases_only: bool,
}

/// A right by the list of `bot.json` that holds it: its kind, where the list is, what one is
/// called, and its names.
struct Kind {
    kind: &'static str,
    list: &'static str,
}

const READ: Kind = Kind { kind: "read", list: "/reach/reads" };
const SERVER: Kind = Kind { kind: "server", list: "/reach/ssh" };
const WEB: Kind = Kind { kind: "web", list: "/reach/http" };
const ACT: Kind = Kind { kind: "action", list: "/actions" };
const BOT: Kind = Kind { kind: "bot", list: "/reach/bots" };
const CODE: Kind = Kind { kind: "code", list: "/reach/code" };
const KINDS: [Kind; 6] = [READ, SERVER, WEB, ACT, BOT, CODE];

/// Puts what `asked` says to the owner, as an ask on the caller's case. `Err` says why not, for
/// the bot.
pub fn propose(
    conn: &Connection,
    repo: &Repo,
    caller: Caller,
    case: &Case,
    asked: &Asked,
    now: Millis,
) -> Result<std::result::Result<String, String>> {
    if let Some(why) = kept_out(conn, case)? {
        return Ok(Err(why));
    }
    if let Some(open) = store::optional_i64(
        conn,
        "SELECT id FROM asks WHERE case_id = ?1 AND status = 'open' ORDER BY id LIMIT 1",
        [case.id],
    )? {
        return Ok(Err(format!(
            "The ask {} on this case is still open; withdraw it first, or wait for the answer",
            ask_ref(open)
        )));
    }
    let git = Git::new(&repo.root);
    let head = git.head()?;
    let Some(bot) = repo.bots.get(caller.bot) else {
        return Ok(Err(format!("{} is not in the bots repo any more", caller.bot)));
    };
    let now_is = Now::read(&git, &head, caller.bot)?;
    let mut body = match draw_up(repo, bot, &now_is, asked, now) {
        Ok(body) => body,
        Err(why) => return Ok(Err(why)),
    };
    body["base"] = base(&git, &head, repo.commit.as_deref(), &body)?;
    // With every right ticked the repo must load; with fewer it names less of what is there.
    let files = files(&git, &head, &body, &all_rights(&body))?;
    if files.is_empty() {
        return Ok(Err("That is what you are already".into()));
    }
    let checker = Author { name: "codescope-bots", email: "check@codescope-bots.invalid" };
    let commit = git.commit_files(&head, &files, checker, "check\n", now)?;
    if let Err(error) = Repo::at(&git, &commit) {
        return Ok(Err(format!(
            "The bots repo would not load with this: {}",
            clip(&format!("{error:#}"), 500)
        )));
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
            case: case.id,
            asker: Asker::Bot(caller.bot),
            question: &asked.summary,
            options: vec![
                option(YES, if bot.soul { "Change it" } else { "Start" }),
                option("B", "Not yet"),
            ],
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
    let proposal = proposals::insert(conn, ask, ACTION, &draft, now)?;
    let rights = all_rights(&draft.body).len();
    Ok(Ok(format!(
        "Asked the owner as {}, with who you will be as {}. They tick which of the {rights} \
         rights you get, if any. Asking ends the wake: stop here. Their answer wakes you again.",
        ask_ref(ask),
        proposals::proposal_ref(proposal),
    )))
}

/// Why the bot may not say who it is on `case`; `None` when it may. Nothing from outside may reach
/// a soul.
fn kept_out(conn: &Connection, case: &Case) -> Result<Option<String>> {
    Ok(not_clean(conn, case)?.map(|why| {
        format!(
            "Who you are is proposed only in a chat your owner started that holds nothing from \
             outside, and {why}. Ask your owner to start a new chat about it"
        )
    }))
}

/// Whether the owner started `case`: their message, or the bot they made, is the first on it.
pub(crate) fn is_owners(conn: &Connection, case: i64) -> Result<bool> {
    let sql = "SELECT e.origin = 'owner' OR (e.connector = 'host' AND e.kind = 'bot.made')
               FROM case_events ce JOIN events e ON e.id = ce.event_id
               WHERE ce.case_id = ?1 ORDER BY e.id LIMIT 1";
    let owners: Option<bool> = conn.query_row(sql, [case], |row| row.get(0)).optional()?;
    Ok(owners == Some(true))
}

/// Why `case` is no clean chat: one the owner started, without outside text or the output of a
/// read in it. `None` when it is one.
pub(crate) fn not_clean(conn: &Connection, case: &Case) -> Result<Option<&'static str>> {
    let read = "SELECT 1 FROM reads WHERE case_id = ?1 LIMIT 1";
    // The note of the bot that moved the chat here says no more than that chat held, so it makes
    // a clean one no less clean; what that bot saw there is on this case too.
    let bot = "SELECT 1 FROM case_events ce JOIN events e ON e.id = ce.event_id
               WHERE ce.case_id = ?1 AND e.origin = 'bot'
                 AND NOT (e.connector = 'host' AND e.kind = 'bot.handed') LIMIT 1";
    let why = if case.kind != CaseKind::Chat || !is_owners(conn, case.id)? {
        "your owner did not start this one"
    } else if case.tainted {
        "this one has had outside text"
    } else if store::optional_i64(conn, read, [case.id])?.is_some() {
        "you made a read in this one"
    } else if store::optional_i64(conn, bot, [case.id])?.is_some() {
        "another bot wrote in this one"
    } else {
        return Ok(None);
    };
    Ok(Some(why))
}

/// The bot's files as a commit has them.
struct Now {
    config: Value,
    watches: Vec<Value>,
    soul: Option<String>,
    /// Every file under its folder.
    files: Vec<String>,
    /// The `SKILL.md` of each skill, by name.
    skills: BTreeMap<String, String>,
}

impl Now {
    fn read(git: &Git, commit: &str, bot: &str) -> Result<Now> {
        let at = |file: &str| format!("bots/{bot}/{file}");
        let config = git.read(commit, &at("bot.json"))?.context("the bot has no bot.json")?;
        let files = git.files(commit, &format!("bots/{bot}"))?;
        let mut skills = BTreeMap::new();
        for path in &files {
            let inside = path.strip_prefix(&at("skills/"));
            let name = inside.and_then(|path| path.strip_suffix("/SKILL.md"));
            if let Some(name) = name.filter(|name| !name.contains('/'))
                && let Some(text) = git.read(commit, path)?
            {
                skills.insert(name.to_string(), text);
            }
        }
        Ok(Now {
            config: serde_json::from_str(&config)?,
            watches: watches_at(git, commit, bot)?,
            soul: git.read(commit, &at("SOUL.md"))?,
            files,
            skills,
        })
    }
}

fn watches_at(git: &Git, commit: &str, bot: &str) -> Result<Vec<Value>> {
    let watches = git.read(commit, &format!("bots/{bot}/watches.json"))?;
    Ok(watches.map(|text| serde_json::from_str(&text)).transpose()?.unwrap_or_default())
}

/// Refuses a list longer than the tool says it may be, before anything goes through it.
fn within(asked: &Asked) -> std::result::Result<(), String> {
    for (what, count, most) in [
        ("skills", asked.skills.len(), SKILLS_MAX),
        ("watches", asked.watches.len(), WATCHES_MAX),
        ("reads", asked.reads.len(), RIGHTS_MAX),
        ("servers", asked.servers.len(), RIGHTS_MAX),
        ("web", asked.web.len(), RIGHTS_MAX),
        ("actions", asked.actions.len(), RIGHTS_MAX),
        ("bots", asked.bots.len(), RIGHTS_MAX),
        ("code", asked.code.len(), RIGHTS_MAX),
        ("drop", asked.drop.len(), RIGHTS_MAX),
        ("not_possible", asked.not_possible.len(), NOT_POSSIBLE_MAX),
    ] {
        if count > most {
            return Err(format!("{what} takes {most} at most in one proposal, not {count}"));
        }
    }
    Ok(())
}

/// The proposal's body, all but its `base`: what its ask shows, and what approving it writes.
fn draw_up(
    repo: &Repo,
    bot: &Bot,
    now_is: &Now,
    asked: &Asked,
    now: Millis,
) -> std::result::Result<Value, String> {
    within(asked)?;
    written::line(&asked.summary, "The summary", SUMMARY_MAX)?;
    if !bot.soul && (asked.soul.is_none() || asked.purpose.is_none()) {
        return Err("You have no soul yet, so a proposal gives your soul and your purpose".into());
    }
    for line in &asked.not_possible {
        written::line(line, "A line of not_possible", SUMMARY_MAX)?;
    }
    let mut body = json!({
        "option": YES, "action": ACTION, "effect": Effect::Change, "bot": bot.id,
        "name": bot.config.name, "new": !bot.soul, "not_possible": asked.not_possible,
        "drops": asked.drop, "commits": { "bots": repo.commit },
        "valid_until": rfc3339(now + VALID), "was": {},
    });
    if let Some(purpose) = &asked.purpose {
        written::line(purpose, "The purpose", PURPOSE_MAX)?;
        body["purpose"] = json!(purpose.trim());
        body["was"]["purpose"] = now_is.config["purpose"].clone();
    }
    if let Some(soul) = &asked.soul {
        long_text(soul, "The soul")?;
        body["soul"] = json!(format!("{}\n", soul.trim_end()));
        body["was"]["soul"] = json!(now_is.soul);
    }
    let mut config = now_is.config.clone();
    if let Some(purpose) = body.get("purpose") {
        config["purpose"] = purpose.clone();
    }
    let dropped = drops(&bot.id, &asked.drop, now_is, &mut config)?;
    body["skills"] = skills(&asked.skills, now_is, &dropped, &mut body)?;
    body["drop_files"] = json!(dropped.files);
    let mut rights = Vec::new();
    for (kind, names) in [
        (READ, &asked.reads),
        (SERVER, &asked.servers),
        (WEB, &asked.web),
        (ACT, &asked.actions),
        (BOT, &asked.bots),
        (CODE, &asked.code),
    ] {
        for name in names {
            let has = listed(&config, kind.list).any(|held| held == name);
            let key = format!("{}:{name}", kind.kind);
            if dropped.keys.contains(&key) {
                return Err(format!("{key:?} is both asked for and dropped"));
            }
            let mut right = right(repo, &bot.id, &kind, name)?;
            if !has && !rights.iter().any(|known: &Value| known["key"] == json!(key)) {
                right["key"] = json!(key);
                rights.push(right);
            }
        }
    }
    body["watches"] = watches(repo, bot, now_is, asked, &dropped, &mut rights, now)?;
    let soul = now_is.soul.as_deref().filter(|_| asked.soul.is_none());
    let purpose = now_is.config["purpose"].as_str().filter(|_| asked.purpose.is_none());
    for (what, text) in [("soul", soul), ("purpose", purpose)] {
        let time = text.and_then(|text| old_time(text, now_is, &body["watches"]));
        if let Some(time) = time {
            return Err(format!(
                "Your {what} still names {time}, and with this no schedule of yours wakes you \
                 then. Give your whole {what} along, without the times at which you wake"
            ));
        }
    }
    if rights.len() > RIGHTS_MAX {
        return Err(format!("A proposal asks for {RIGHTS_MAX} rights at most"));
    }
    body["rights"] = json!(rights);
    body["config"] = config;
    Ok(body)
}

fn long_text(text: &str, what: &str) -> std::result::Result<(), String> {
    written::message(text, what, SOUL_MAX)?;
    let lines = text.trim_end().lines().count();
    if lines > SOUL_LINES {
        return Err(format!("{what} is {lines} lines; it takes {SOUL_LINES} at most"));
    }
    Ok(())
}

/// What the bot gives up, taken out of its `config`.
struct Dropped {
    keys: BTreeSet<String>,
    /// The files of the skills it drops.
    files: Vec<String>,
}

fn drops(
    bot: &str,
    asked: &[String],
    now_is: &Now,
    config: &mut Value,
) -> std::result::Result<Dropped, String> {
    let (mut keys, mut files) = (BTreeSet::new(), Vec::new());
    for key in asked {
        if !keys.insert(key.clone()) {
            return Err(format!("{:?} is there twice", clip(key, 80)));
        }
        let (kind, name) = key.split_once(':').unwrap_or((key, ""));
        let there = if let Some(kind) = KINDS.iter().find(|known| known.kind == kind) {
            match config.pointer_mut(kind.list).and_then(Value::as_array_mut) {
                Some(held) => {
                    let before = held.len();
                    held.retain(|one| one != name);
                    held.len() < before
                }
                None => false,
            }
        } else if kind == "watch" {
            now_is.watches.iter().any(|watch| watch["id"] == name)
        } else if kind == "skill" && now_is.skills.contains_key(name) {
            let folder = format!("bots/{bot}/skills/{name}/");
            files.extend(now_is.files.iter().filter(|path| path.starts_with(&folder)).cloned());
            true
        } else {
            false
        };
        if !there {
            return Err(format!(
                "You have no {:?} to drop; name it as read:<id>, server:<name>, web:<name>, \
                 action:<id>, bot:<id>, code:<repository>, watch:<id> or skill:<name>",
                clip(key, 80)
            ));
        }
    }
    Ok(Dropped { keys, files })
}

/// The skills as the ask shows them: those it adds or replaces, whole.
fn skills(
    asked: &[SkillAsked],
    now_is: &Now,
    dropped: &Dropped,
    body: &mut Value,
) -> std::result::Result<Value, String> {
    let mut names: BTreeSet<&str> = now_is.skills.keys().map(String::as_str).collect();
    let before = names.len();
    names.retain(|name| !dropped.keys.contains(&format!("skill:{name}")));
    let mut shown = Vec::new();
    for skill in asked {
        let what = format!("The skill {:?}", clip(&skill.name, 40));
        if !is_name(&skill.name) {
            return Err(format!("{what}: {NAME_RULE}"));
        }
        long_text(&skill.text, &what)?;
        let for_what = skill_description(&skill.text);
        if for_what.is_empty() {
            return Err(format!("{what} does not say on its first line when to use it"));
        }
        if dropped.keys.contains(&format!("skill:{}", skill.name)) {
            return Err(format!("{what} is both written and dropped"));
        }
        if shown.iter().any(|known: &Value| known["name"] == json!(skill.name)) {
            return Err(format!("{what} is there twice"));
        }
        names.insert(&skill.name);
        if let Some(was) = now_is.skills.get(&skill.name) {
            body["was"]["skills"][&skill.name] = json!(was);
        }
        let text = format!("{}\n", skill.text.trim_end());
        shown.push(json!({ "name": skill.name, "for": for_what, "text": text }));
    }
    if asked.iter().map(|skill| skill.text.chars().count()).sum::<usize>() > SKILLS_TEXT {
        return Err(format!("The skills of one proposal hold {SKILLS_TEXT} characters at most"));
    }
    if names.len() > SKILLS_MAX.max(before) {
        return Err(format!("A bot has {SKILLS_MAX} skills at most"));
    }
    Ok(json!(shown))
}

const NAME_RULE: &str = "a name takes lowercase letters, digits and '-', 40 at most";

fn is_name(name: &str) -> bool {
    let letters = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-';
    (1..=40).contains(&name.len()) && name.bytes().all(letters)
}

/// The names in the list at `pointer` of a `bot.json`.
fn listed<'a>(config: &'a Value, pointer: &str) -> impl Iterator<Item = &'a str> {
    let all = config.pointer(pointer).and_then(Value::as_array);
    all.into_iter().flatten().filter_map(Value::as_str)
}

/// A right as the ask shows it: what it is called and what it lets the bot do. `Err` when the
/// host has no such thing.
fn right(
    repo: &Repo,
    bot: &str,
    kind: &Kind,
    name: &str,
) -> std::result::Result<Value, String> {
    let lacks = |file: &str, all: Vec<&String>| {
        let all: Vec<&str> = all.into_iter().map(String::as_str).collect();
        let has = if all.is_empty() { "nothing".to_string() } else { all.join(", ") };
        format!("{file} has no {:?}; it has {}", clip(name, 64), clip(&has, 600))
    };
    let mut right = json!({ "kind": kind.kind, "name": name });
    match kind.kind {
        "read" => {
            right["says"] = match (repo.reads.get(name), repo.look_ups.get(name)) {
                (Some(read), _) => json!(read.display()),
                (None, Some(read)) => json!(crate::connection::display(read)),
                (None, None) => {
                    let all = repo.reads.keys().chain(repo.look_ups.keys()).collect();
                    return Err(lacks("The host", all));
                }
            };
        }
        "action" => {
            let Some(action) = repo.actions.get(name) else {
                return Err(lacks("actions.json", repo.actions.keys().collect()));
            };
            right["says"] = json!(action.summary());
            right["effect"] = json!(action.effect);
            right["policy"] = json!(action.default);
            let rules = action.rules.iter();
            right["rules"] =
                rules.map(|rule| json!({ "when": rule.when, "policy": rule.policy })).collect();
        }
        "bot" => {
            let others = || repo.bots.values().filter(|other| other.soul && other.id != bot);
            let Some(other) = others().find(|other| other.id == name) else {
                return Err(lacks("The host", others().map(|other| &other.id).collect()));
            };
            right["says"] = json!(format!(
                "ask {} things, which answers with what it may reach itself: {}",
                other.config.name, other.config.purpose
            ));
        }
        "code" => {
            let all = crate::code::sources(&repo.host, &repo.connectors);
            if !all.contains_key(name) {
                return Err(lacks("The host", all.keys().collect()));
            }
            right["says"] = json!("read all its source code, at the newest commit");
        }
        _ if !is_host_pattern(name) => {
            return Err(format!(
                "{:?} is not a host's name: lowercase, without an address around it, and only \
                 its first label may hold * or ?",
                clip(name, 100)
            ));
        }
        "server" => right["says"] = json!(format!("its read commands on {name}, over SSH")),
        _ => right["says"] = json!(format!("its read commands on {name}, over HTTP")),
    }
    Ok(right)
}

/// Every watch the bot will have, with the one it replaces (`was`), the right it needs (`right`)
/// and how often its schedule wakes the bot in 30 days (`a_month`). The rights join `rights`.
fn watches(
    repo: &Repo,
    bot: &Bot,
    now_is: &Now,
    asked: &Asked,
    dropped: &Dropped,
    rights: &mut Vec<Value>,
    now: Millis,
) -> std::result::Result<Value, String> {
    let mut all: Vec<Value> = now_is
        .watches
        .iter()
        .filter(|watch| {
            let id = watch["id"].as_str().unwrap_or_default();
            !dropped.keys.contains(&format!("watch:{id}"))
        })
        .map(|watch| json!({ "watch": watch, "was": watch }))
        .collect();
    let before = now_is.watches.len();
    let mut seen = BTreeSet::new();
    for wanted in &asked.watches {
        let what = format!("The watch {:?}", clip(&wanted.id, 40));
        if !is_name(&wanted.id) {
            return Err(format!("{what}: {NAME_RULE}"));
        }
        if !seen.insert(&wanted.id) || dropped.keys.contains(&format!("watch:{}", wanted.id)) {
            return Err(format!("{what} is there twice, or both written and dropped"));
        }
        written::block(&wanted.prompt, &format!("{what}'s prompt"), PROMPT_MAX)?;
        let at = all.iter().position(|one| one["watch"]["id"] == json!(wanted.id));
        let was = at.map(|at| all[at]["was"].clone());
        let watch = merged(repo, bot, wanted, was.as_ref());
        let watch = watch.map_err(|why| format!("{what}: {why}"))?;
        let mut one = json!({ "watch": watch, "was": was });
        if let Some(right) = event_right(repo, &now_is.watches, &watch) {
            one["right"] = right["key"].clone();
            if !rights.iter().any(|known| known["key"] == right["key"]) {
                rights.push(right);
            }
        }
        match at {
            Some(at) => all[at] = one,
            None => all.push(one),
        }
    }
    if all.len() > WATCHES_MAX.max(before) {
        return Err(format!("A bot has {WATCHES_MAX} watches at most"));
    }
    if let Some((gone, freed)) = freed(repo, &now_is.watches, &all) {
        return Err(format!(
            "The watch {gone:?} holds back events that {freed:?} would then wake you with, so only \
             your owner changes it, in the bots repo"
        ));
    }
    // `kept` is what the owner's own schedules come to, those that stay as they are.
    let (mut most, mut kept) = (0, 0);
    for one in &mut all {
        if one["watch"].get("schedule").is_some() {
            one["a_month"] = json!(a_month(&one["watch"], now));
        }
        // Without its right the watch stays as it was, which can be a schedule.
        let stays = !one["right"].is_null() || one["watch"]["schedule"] == one["was"]["schedule"];
        let was = if stays { a_day(&one["was"]) } else { 0 };
        most += a_day(&one["watch"]).max(was);
        kept += was;
    }
    if most > WAKES_A_DAY.max(kept) {
        return Err(format!(
            "Your schedules together could wake you {most} times on one day, and {WAKES_A_DAY} is \
             the most"
        ));
    }
    Ok(json!(all))
}

/// The watch `wanted` gives, over the one it replaces: what only the owner sets on that one, such
/// as a pause or a precheck, stays.
fn merged(
    repo: &Repo,
    bot: &Bot,
    wanted: &WatchAsked,
    was: Option<&Value>,
) -> std::result::Result<Value, String> {
    // Another kind of trigger makes another watch of it, but for what the owner set on either.
    let fresh = |kind: CaseKind| {
        let mut watch = json!({ "id": wanted.id, "kind": kind });
        for key in ["paused", "priority"] {
            if let Some(set) = was.and_then(|was| was.get(key)) {
                watch[key] = set.clone();
            }
        }
        watch
    };
    let same_kind = |key: &str| was.filter(|was| was.get(key).is_some_and(|on| !on.is_null()));
    let (key, value, mut watch) = match (&wanted.cron, &wanted.connector) {
        (Some(cron), None) => {
            if wanted.event.is_some() || wanted.open_cases_only {
                return Err("event and open_cases_only go with a connector".into());
            }
            let cron = cron.split_whitespace().collect::<Vec<_>>().join(" ");
            if cron.len() > CRON_MAX {
                return Err(format!("a cron takes {CRON_MAX} characters at most"));
            }
            let minute = cron.split(' ').next().unwrap_or_default();
            if minute.parse::<u32>().is_err() {
                return Err(format!(
                    "the cron {:?} needs one number as its minute: a bot wakes itself once an \
                     hour at most",
                    clip(&cron, 60)
                ));
            }
            let quiet = repo.owner.reach.quiet.as_ref().and_then(|quiet| quiet.tz.clone());
            let Some(tz) = wanted.tz.clone().or(quiet) else {
                return Err("a cron needs its tz, such as Europe/Amsterdam".into());
            };
            When::parse(&cron, &tz).map_err(|error| clip(&format!("{error:#}"), 300))?;
            let mut schedule = json!({ "cron": cron, "tz": tz });
            let old = same_kind("schedule");
            if let Some(grace) = old.and_then(|was| was["schedule"].get("grace")) {
                schedule["grace"] = grace.clone();
            }
            let watch = old.cloned().unwrap_or_else(|| fresh(CaseKind::Chat));
            ("schedule", schedule, watch)
        }
        (None, Some(connector)) => {
            if wanted.tz.is_some() {
                return Err("tz goes with a cron".into());
            }
            let on = trigger(repo, connector, wanted.event.as_deref())?;
            let case = if wanted.open_cases_only { "attach" } else { "open" };
            let kind = match repo.connectors.get(connector).map(|c| c.kind()) {
                Some("mail" | "freescout") => CaseKind::Support,
                _ => CaseKind::Incident,
            };
            let mut watch = same_kind("on").cloned().unwrap_or_else(|| fresh(kind));
            watch["case"] = json!(case);
            ("on", on, watch)
        }
        _ => return Err("it needs a cron or a connector, and not both".into()),
    };
    if watch.get(key) != Some(&value) {
        // What wakes it is new, so it gets no more than a bot may give itself.
        let own = watch.get("priority").filter(|own| !own.is_null());
        let priority = own.cloned().unwrap_or(json!(bot.config.priority));
        if priority == json!(Priority::Urgent) {
            watch["priority"] = json!(Priority::Normal);
        }
        watch[key] = value;
    }
    watch["prompt"] = json!(wanted.prompt.trim());
    Ok(watch)
}

/// The `on` of a watch; `Err` when the host has no such connector or event.
fn trigger(
    repo: &Repo,
    connector: &str,
    event: Option<&str>,
) -> std::result::Result<Value, String> {
    let Some(there) = repo.connectors.get(connector) else {
        let all: Vec<&str> = repo.connectors.keys().map(String::as_str).collect();
        let has = if all.is_empty() { "none".to_string() } else { all.join(", ") };
        return Err(format!(
            "connectors.json has no {:?}; it has {}",
            clip(connector, 64),
            clip(&has, 600)
        ));
    };
    let known = there.events();
    if known.is_some_and(<[_]>::is_empty) {
        return Err(format!("{connector} reports nothing that can wake a bot"));
    }
    let Some(event) = event else {
        return Ok(json!({ "connector": connector }));
    };
    let letters = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-');
    let fits = (1..=64).contains(&event.len()) && event.bytes().all(letters);
    if !fits || known.is_some_and(|known| !known.contains(&event)) {
        let known = known.map(|known| format!("; it reports {}", known.join(", ")));
        return Err(format!(
            "{connector} reports no event {:?}{}",
            clip(event, 64),
            known.unwrap_or_default()
        ));
    }
    Ok(json!({ "connector": connector, "kind": event }))
}

fn joins(watch: &Value) -> bool {
    watch["case"] == json!("attach")
}

/// What `watch` does with event `kind` of `connector`: 0 nothing, 1 puts it on an open case, 2
/// wakes the bot on an open case, 3 opens one for it. `kind` is `None` for any no watch names.
fn strength(watch: &Value, connector: &str, kind: Option<&str>) -> u8 {
    let on = &watch["on"];
    let named = on["kind"].as_str();
    let other = on["connector"] != connector || named.is_some_and(|named| Some(named) != kind);
    if other || watch["paused"] == json!(true) {
        return 0;
    }
    if watch["wake"] == json!(false) { 1 } else if joins(watch) { 2 } else { 3 }
}

/// The events of `connector` that `watches` can tell apart.
fn kinds<'a>(
    repo: &Repo,
    watches: impl IntoIterator<Item = &'a Value>,
    connector: &str,
) -> BTreeSet<Option<&'a str>> {
    let known = repo.connectors.get(connector).and_then(|there| there.events());
    let named = watches.into_iter().filter(|watch| watch["on"]["connector"] == connector);
    let named = named.filter_map(|watch| watch["on"]["kind"].as_str());
    named.chain(known.into_iter().flatten().copied()).map(Some).chain([None]).collect()
}

/// The first of `watches` that event `kind` of `connector` reaches, with what it does: as in the
/// router, one after it does not see the event.
fn first(watches: &[Value], connector: &str, kind: Option<&str>) -> Option<(usize, u8)> {
    let mut each = watches.iter().map(|watch| strength(watch, connector, kind)).enumerate();
    each.find(|(_, strength)| *strength > 0)
}

/// A watch of `held` that `all` drops or turns to other events, and the one after it that would
/// then do more with an event than the bot has now.
fn freed(repo: &Repo, held: &[Value], all: &[Value]) -> Option<(String, String)> {
    for (at, old) in held.iter().enumerate() {
        let Some(connector) = old["on"]["connector"].as_str() else { continue };
        let new = all.iter().find(|one| one["watch"]["id"] == old["id"]);
        for kind in kinds(repo, held, connector) {
            let Some((_, does)) = first(held, connector, kind).filter(|(first, _)| *first == at)
            else {
                continue;
            };
            if new.is_some_and(|new| strength(&new["watch"], connector, kind) > 0) {
                continue;
            }
            let mut after = held[at + 1..].iter();
            if let Some(freed) = after.find(|one| strength(one, connector, kind) > does) {
                let id = |watch: &Value| watch["id"].as_str().unwrap_or_default().to_string();
                return Some((id(old), id(freed)));
            }
        }
    }
    None
}

/// The right `watch` needs to be woken by its events; `None` for a schedule, a paused watch, or
/// events that wake the bot as much already.
fn event_right(repo: &Repo, held: &[Value], watch: &Value) -> Option<Value> {
    let connector = watch["on"]["connector"].as_str()?;
    let event = watch["on"]["kind"].as_str();
    let gains = |kind: &Option<&str>| {
        let before = first(held, connector, *kind).map_or(0, |(_, does)| does);
        strength(watch, connector, *kind) > before
    };
    if !kinds(repo, held.iter().chain([watch]), connector).iter().any(gains) {
        return None;
    }
    // The kind of a webhook's event is free text, so what a watch does with it goes in front.
    let right = if joins(watch) { "open-case-event" } else { "event" };
    let (key, mut says) = match event {
        Some(event) => (format!("{right}:{connector}/{event}"), format!("every {event}")),
        None => (format!("{right}:{connector}"), "every event".to_string()),
    };
    says.push_str(&format!(" of {connector} ({})", repo.connectors.get(connector)?.kind()));
    if joins(watch) {
        says.push_str(", on a case that is open already");
    }
    Some(json!({ "key": key, "kind": "event", "name": connector, "event": event, "says": says }))
}

/// The schedule of `watch`; `None` for one that is paused or has none.
fn schedule(watch: &Value) -> Option<When> {
    let field = |key: &str| watch["schedule"][key].as_str().unwrap_or_default();
    let paused = watch["paused"] == json!(true);
    When::parse(field("cron"), field("tz")).ok().filter(|_| !paused)
}

/// A time of day that `text` names, at which a schedule wakes the bot now and none of `watches`
/// does.
fn old_time(text: &str, now_is: &Now, watches: &Value) -> Option<String> {
    let stays: BTreeSet<String> =
        watches.as_array()?.iter().flat_map(|one| times(&one["watch"])).collect();
    let gone = now_is.watches.iter().flat_map(times).filter(|time| !stays.contains(time));
    gone.into_iter().find(|time| {
        // `07:00` is also written `7:00`, and `17:00` is another time.
        let short = time.strip_prefix('0').unwrap_or(time);
        text.match_indices(short).any(|(at, _)| {
            let before = text[..at].strip_suffix('0').filter(|_| short != time);
            let before = before.unwrap_or(&text[..at]);
            let after = &text[at + short.len()..];
            !before.ends_with(|c: char| c.is_ascii_digit() || c == ':')
                && !after.starts_with(|c: char| c.is_ascii_digit())
        })
    })
}

/// The times of day, as `07:00`, of a schedule that names its minute and its hours; none while it
/// is paused.
fn times(watch: &Value) -> Vec<String> {
    if schedule(watch).is_none() {
        return Vec::new();
    }
    let cron = watch["schedule"]["cron"].as_str().unwrap_or_default();
    let mut fields = cron.split_whitespace();
    let (minute, hours) = (fields.next().unwrap_or_default(), fields.next().unwrap_or_default());
    let Ok(minute) = minute.parse::<u32>() else {
        return Vec::new();
    };
    let hours = hours.split(',').filter_map(|hour| hour.parse::<u32>().ok());
    hours.map(|hour| format!("{hour:02}:{minute:02}")).collect()
}

/// The most times `watch` wakes its bot on one day by its schedule, in any season.
fn a_day(watch: &Value) -> usize {
    schedule(watch).map_or(0, |when| when.most_a_day())
}

/// How often `watch` wakes its bot in the 30 days after `now`.
fn a_month(watch: &Value, now: Millis) -> usize {
    let Some(when) = schedule(watch) else {
        return 0;
    };
    std::iter::successors(when.next_after(now), |at| when.next_after(*at))
        .take_while(|at| *at <= now + 30 * DAY)
        .take(MONTH_MAX)
        .count()
}

/// The keys of every right `body` asks for.
fn all_rights(body: &Value) -> BTreeSet<String> {
    let all = body["rights"].as_array().into_iter().flatten();
    all.filter_map(|right| right["key"].as_str()).map(str::to_string).collect()
}

/// `ticked` as a set, when `body` asks for each of them; `Err` names one it does not ask for.
pub fn ticked(body: &Value, ticked: &[String]) -> std::result::Result<BTreeSet<String>, String> {
    let all = all_rights(body);
    match ticked.iter().find(|key| !all.contains(*key)) {
        Some(other) => Err(clip(other, 100)),
        None => Ok(ticked.iter().cloned().collect()),
    }
}

/// The rights of `body` that are not in `ticked`.
pub fn not_given(body: &Value, ticked: &BTreeSet<String>) -> Vec<String> {
    all_rights(body).difference(ticked).cloned().collect()
}

/// What a proposal rests on, by path: git's id of what is there, or null when nothing is. The
/// bot's own files and all its skills as `head` has them, the host's catalogs as it serves them,
/// at `served`.
fn base(git: &Git, head: &str, served: Option<&str>, body: &Value) -> Result<Value> {
    let bot = body["bot"].as_str().unwrap_or_default();
    let mut base = json!({});
    for own in ["bot.json", "watches.json", "SOUL.md", "skills"] {
        let path = format!("bots/{bot}/{own}");
        base[&path] = json!(git.object(head, &path)?);
    }
    for (file, kind) in CATALOGS {
        let asks = body["rights"].as_array().into_iter().flatten().any(|r| r["kind"] == kind);
        if asks {
            base[file] = json!(git.object(served.unwrap_or(head), file)?);
        }
    }
    Ok(base)
}

fn skill_path(bot: &str, skill: &Value) -> String {
    format!("bots/{bot}/skills/{}/SKILL.md", skill["name"].as_str().unwrap_or_default())
}

/// The files that make the bot what `body` says, with the rights in `ticked`: only those that
/// `head` has otherwise.
fn files(git: &Git, head: &str, body: &Value, ticked: &BTreeSet<String>) -> Result<Files> {
    let bot = body["bot"].as_str().context("the proposal names no bot")?;
    let at = |file: &str| format!("bots/{bot}/{file}");
    let mut files = Files::new();
    let mut config = body["config"].clone();
    for right in body["rights"].as_array().into_iter().flatten() {
        let given = right["key"].as_str().is_some_and(|key| ticked.contains(key));
        if let Some(kind) = KINDS.iter().find(|kind| right["kind"] == kind.kind).filter(|_| given) {
            give(&mut config, kind.list, &right["name"]);
        }
    }
    let now = git.read(head, &at("bot.json"))?.unwrap_or_else(|| "null".into());
    if config != serde_json::from_str::<Value>(&now)? {
        files.push((at("bot.json"), Some(pretty(&config)?)));
    }
    let watches: Vec<&Value> = body["watches"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|one| match one["right"].as_str() {
            Some(right) if !ticked.contains(right) => &one["was"],
            _ => &one["watch"],
        })
        .filter(|watch| !watch.is_null())
        .collect();
    if watches != watches_at(git, head, bot)?.iter().collect::<Vec<_>>() {
        files.push((at("watches.json"), Some(pretty(&json!(watches))?)));
    }
    let soul = body["soul"].as_str().map(|soul| (at("SOUL.md"), soul));
    let skills = body["skills"].as_array().into_iter().flatten();
    let skills = skills.map(|skill| (skill_path(bot, skill), skill["text"].as_str().unwrap_or("")));
    for (path, text) in soul.into_iter().chain(skills) {
        if git.read(head, &path)?.as_deref() != Some(text) {
            files.push((path, Some(text.to_string())));
        }
    }
    for path in body["drop_files"].as_array().into_iter().flatten().filter_map(Value::as_str) {
        if git.read(head, path)?.is_some() {
            files.push((path.to_string(), None));
        }
    }
    Ok(files)
}

/// Adds `name` to the list at `pointer` of `config`, which may not be there yet.
pub(crate) fn give(config: &mut Value, pointer: &str, name: &Value) {
    let mut at = config;
    for key in pointer.trim_start_matches('/').split('/') {
        at = &mut at[key];
    }
    match at.as_array_mut() {
        Some(list) if list.contains(name) => {}
        Some(list) => list.push(name.clone()),
        None => *at = json!([name]),
    }
}

pub(crate) fn pretty(value: &Value) -> Result<String> {
    Ok(format!("{}\n", serde_json::to_string_pretty(value)?))
}

/// The commit that makes the bot what proposal `name`, `body`, says, with the rights in `ticked`,
/// as `device` approved it. Refused as [`OUTDATED`] when a file it rests on changed meanwhile;
/// one that has it all already stays as it is.
pub fn change(body: Value, ticked: BTreeSet<String>, name: &str, device: &str) -> Change {
    let text = |key: &str| body[key].as_str().unwrap_or_default().to_string();
    let bot = (text("name"), text("bot"));
    let what = if body["new"] == json!(true) { "who it is" } else { "what it is, changed" };
    let message =
        format!("bot({}): {what}\n\nAccepted-By: {device}\nProposal: {name}\n", bot.1);
    Arc::new(move |git: &Git, head: &str| {
        let outdated = || {
            Refused::new(
                OUTDATED,
                "The bot's files changed after it proposed this, so nothing was changed. The bot \
                 looks again.",
            )
        };
        if git.read(head, &format!("bots/{}/bot.json", bot.1))?.is_none() {
            return Ok(Err(outdated()));
        }
        let files = files(git, head, &body, &ticked)?;
        if !files.is_empty() {
            for (path, was) in body["base"].as_object().into_iter().flatten() {
                if json!(git.object(head, path)?) != *was {
                    return Ok(Err(outdated()));
                }
            }
        }
        Ok(Ok(Edit { files, bot: bot.clone(), message: message.clone() }))
    })
}

/// Takes what only an open proposal's ask needs out of `body`, for one that is settled: the texts
/// are in git then, or were never taken.
pub fn shorten(body: &mut Value) {
    if let Some(fields) = body.as_object_mut() {
        for key in ["was", "config", "base", "soul", "skills"] {
            fields.remove(key);
        }
    }
}

#[cfg(test)]
mod tests;
