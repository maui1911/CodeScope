//! A mailbox connected from a chat: its owner writes the address there, the host finds its servers
//! ([`super::servers`]) and shows them in a form that takes the password, and it signs in with that
//! before it keeps any of it. No wake works it out, as there is nothing to read up on. See
//! `docs/bots/new-bot.md` §8.4.

use std::collections::BTreeSet;
use std::time::Duration;

use anyhow::Result;
use rusqlite::{Connection as Db, OptionalExtension, params};
use serde::Deserialize;
use serde_json::{Value, json};

use super::call::{Why, in_words};
use super::servers::{NoServers, Servers};
use super::working::{self, Form, Written};
use crate::actions::Effect;
use crate::cases;
use crate::character;
use crate::config::Repo;
use crate::connectors::{self, Connector, Imap, Mailbox, Smtp};
use crate::proposals;
use crate::reads::clip;
use crate::store::ask_ref;
use crate::time::{Millis, rfc3339};
use crate::tools::Caller;
use crate::{drafts, imap, sending};

/// The tool a bot asks for a mailbox with.
pub const TOOL: &str = "connect_mailbox";
/// What the form has as its action; no action of `actions.json` can be called that.
pub const ACTION: &str = "~mailbox";

const ADDRESS_MAX: usize = 254;
const NAME_MAX: usize = 24;
/// How long signing in may take at each server, in all and for one answer.
const TRY_WITHIN: Duration = Duration::from_secs(30);
const ANSWER_WITHIN: Duration = Duration::from_secs(15);

/// What `tools/list` says of it.
pub fn tool() -> Value {
    json!({
        "name": TOOL,
        "description": "Have a mailbox connected. The host finds its servers by the address, and \
                        your owner gets a form for the password. You never see the password: do \
                        not ask for one. Works in a chat your owner started that holds nothing \
                        from outside. You get its mail only through a watch on it, or its read.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "address": { "type": "string", "maxLength": ADDRESS_MAX,
                             "description": "The mail address, as your owner wrote it in this \
                                             chat. Ask for it when they did not." },
                "sends": { "type": "boolean",
                           "description": "Whether you need to answer mail: you write a draft, \
                                           and your owner approves each one before it is sent. \
                                           Only when they want that." },
                "imap": { "type": "string", "maxLength": 300,
                          "description": "The server for incoming mail, only when the host could \
                                          not find it and your owner wrote it here, such as \
                                          imap.example.org or imap.example.org:993." },
                "smtp": { "type": "string", "maxLength": 300,
                          "description": "The server for outgoing mail, in the same way." },
                "user": { "type": "string", "maxLength": ADDRESS_MAX,
                          "description": "The name to sign in with, only when your owner wrote \
                                          here that it is not the address." }
            },
            "required": ["address"],
            "additionalProperties": false
        }
    })
}

/// What a bot gives [`TOOL`].
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Asked {
    address: String,
    #[serde(default)]
    sends: bool,
    #[serde(default)]
    imap: Option<String>,
    #[serde(default)]
    smtp: Option<String>,
    #[serde(default)]
    user: Option<String>,
}

impl Asked {
    /// Reads `arguments`; `Err` says what is wrong with them, for the bot.
    pub fn read(arguments: &Value) -> Result<Asked, String> {
        let mut asked: Asked = serde_json::from_value(arguments.clone())
            .map_err(|error| format!("{TOOL} could not read its arguments: {error}"))?;
        asked.address = asked.address.trim().to_ascii_lowercase();
        for field in [&mut asked.imap, &mut asked.smtp, &mut asked.user] {
            let text = field.take().map(|text| text.trim().to_string());
            *field = text.filter(|text| !text.is_empty());
        }
        let ascii = asked.address.is_ascii() && asked.address.len() <= ADDRESS_MAX;
        if !ascii || !drafts::deliverable(&asked.address) {
            return Err(format!("{:?} is no mail address", clip(&asked.address, 100)));
        }
        if asked.imap.is_none() && asked.smtp.is_some() {
            return Err("Give imap too: the host takes both from your owner, or finds both".into());
        }
        Ok(asked)
    }

    /// The servers the host finds for it; `Err` says why there are none, for the bot.
    pub async fn servers(&self) -> Result<Servers, String> {
        let found = super::servers::find(&self.address, self.sends).await;
        found.map_err(|why| no_servers(&self.address, why))
    }

    /// The servers its owner named; `None` when the host is to find them.
    pub fn named(&self) -> Result<Option<Servers>, String> {
        let Some(imap) = &self.imap else { return Ok(None) };
        let (host, port) = server(imap)?;
        let tls = !connectors::is_loopback(&host);
        let smtp = match self.smtp.as_deref().map(server).transpose()? {
            Some((host, port)) => {
                let tls = !connectors::is_loopback(&host);
                // The port of mail programs, where a server starts without TLS.
                let starttls = tls && port == Some(587);
                Some(Smtp { host, port, tls, starttls })
            }
            None => None,
        };
        Ok(Some(Servers {
            imap: Imap { host, port, tls },
            smtp,
            user: self.address.clone(),
            found: "You wrote these servers in the chat.".into(),
            help: String::new(),
        }))
    }
}

/// What the door found for a call of [`TOOL`]: what was asked, with the servers, or why there are
/// none.
pub type Found = Result<(Asked, Servers), String>;

/// The host and port in `text`, such as `imap.example.org:993`.
fn server(text: &str) -> Result<(String, Option<u16>), String> {
    let wrong = || format!("{:?} is no server such as imap.example.org", clip(text, 100));
    let (host, port) = match text.split_once(':') {
        Some((host, port)) => (host, Some(port.parse::<u16>().map_err(|_| wrong())?)),
        None => (text, None),
    };
    let letter = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-');
    if host.is_empty() || !host.bytes().all(letter) || port == Some(0) {
        return Err(wrong());
    }
    Ok((host.to_ascii_lowercase(), port))
}

/// Why `asked` is not looked at on `case`; the host goes on no network for it before this. `Err`
/// is for the bot.
pub fn may(conn: &Db, case: &cases::Case, asked: &Asked) -> Result<Result<(), String>> {
    if let Some(why) = character::not_clean(conn, case)? {
        return Ok(Err(format!(
            "A mailbox is asked for only in a chat your owner started that holds nothing from \
             outside, and {why}. Ask your owner to start a new chat about it"
        )));
    }
    let mut named = vec![("address", Written::Address(asked.address.clone()))];
    let servers = match asked.named() {
        Ok(servers) => servers,
        Err(why) => return Ok(Err(why)),
    };
    if let Some(Servers { imap, smtp, .. }) = servers {
        // The port it goes to, and the host alone only where that has no other.
        let ways = |host: &str, port: u16, usual: u16| {
            let mut ways = vec![format!("{host}:{port}")];
            ways.extend((port == usual).then(|| host.to_string()));
            Written::Host(ways)
        };
        let usual = Imap { port: None, ..imap.clone() }.port();
        named.push(("imap", ways(&imap.host, imap.port(), usual)));
        if let Some(smtp) = smtp {
            let usual = Smtp { port: None, starttls: false, ..smtp.clone() }.port();
            named.push(("smtp", ways(&smtp.host, smtp.port(), usual)));
        }
    }
    if let Some(user) = &asked.user {
        named.push(("user", Written::Name(user.clone())));
    }
    for (what, written) in named {
        if !working::owner_wrote(conn, case.id, &written)? {
            return Ok(Err(format!(
                "Your owner has not written that {what} in this chat, and the password goes \
                 where it says. Have them write it here first"
            )));
        }
    }
    Ok(Ok(()))
}

/// What the bot hears when there are no servers for `address`.
fn no_servers(address: &str, why: NoServers) -> String {
    let domain = address.rsplit_once('@').map_or(address, |(_, domain)| domain);
    match why {
        NoServers::Account => format!(
            "The provider of {domain} takes only a sign-in with an account, which the host can't \
             do yet. Tell your owner; a mailbox elsewhere that this one forwards to does work"
        ),
        NoServers::Closed => format!(
            "The provider of {domain} lets no other program read a mailbox. Tell your owner; a \
             mailbox elsewhere that this one forwards to may work"
        ),
        NoServers::Unknown => format!(
            "The host found no mail servers for {domain}. Ask your owner which ones their mail \
             program has for incoming (IMAP) and for outgoing mail (SMTP). When they wrote them \
             here, call {TOOL} again with imap and smtp"
        ),
    }
}

/// Puts the mailbox that was asked for before the owner, as a form in `case`, with its servers.
/// `secrets` are the names the secret store holds. `Err` says why not, for the bot.
pub fn propose(
    conn: &Db,
    repo: &Repo,
    caller: Caller,
    case: &cases::Case,
    (asked, servers): (Asked, Servers),
    secrets: &BTreeSet<String>,
    now: Millis,
) -> Result<Result<String, String>> {
    if let Err(why) = may(conn, case, &asked)? {
        return Ok(Err(why));
    }
    let before = open_form(conn, case.id)?;
    if before.map(|ask| proposals::is_applying(conn, ask)).transpose()? == Some(true) {
        return Ok(Err("The owner just approved the one before; end the wake".into()));
    }
    let body = match draw_up(repo, caller.bot, &asked, servers, secrets, now) {
        Ok(body) => body,
        Err(why) => return Ok(Err(why)),
    };
    let question = format!("Connect the mailbox {}?", asked.address);
    let form = Form { chat: case.id, action: ACTION, question: &question, before };
    let ask = match working::put(conn, repo, &form, body, now)? {
        Ok(ask) => ask,
        Err(why) => return Ok(Err(why)),
    };
    Ok(Ok(format!(
        "Your owner has a form in this chat now ({}), with a field for the password. Nothing is \
         connected before they answer it, and you wake when they did. Tell them in a line that \
         the form is there and that the password goes only in it. Then go on with what else there \
         is, or end.",
        ask_ref(ask)
    )))
}

/// The form for a mailbox that still waits on `case`.
fn open_form(conn: &Db, case: i64) -> Result<Option<i64>> {
    let sql = "SELECT asks.id FROM asks JOIN proposals ON proposals.ask_id = asks.id
               WHERE asks.case_id = ?1 AND asks.status = 'open'
                 AND json_extract(proposals.body, '$.action') = ?2
               ORDER BY asks.id DESC LIMIT 1";
    Ok(conn.query_row(sql, params![case, ACTION], |row| row.get(0)).optional()?)
}

/// The form's body: what its ask shows, and what approving it writes.
fn draw_up(
    repo: &Repo,
    bot: &str,
    asked: &Asked,
    found: Servers,
    secrets: &BTreeSet<String>,
    now: Millis,
) -> Result<Value, String> {
    let bot = repo.bots.get(bot).ok_or("The bot is gone; end the wake")?;
    let Servers { imap, smtp, user, found, help } = found;
    let user = asked.user.clone().unwrap_or(user);
    if asked.sends && smtp.is_none() {
        return Err(format!(
            "The host found no server that takes mail from {} to send on. Ask your owner which \
             ones their mail program has for incoming (IMAP) and for outgoing mail (SMTP), and \
             call {TOOL} again with imap and smtp when they wrote them here",
            asked.address
        ));
    }
    // A mailbox no bot asked to send from has no server to do it on, whatever a bot may do with
    // another one.
    let smtp = smtp.filter(|_| asked.sends);
    let there = repo.connectors.iter().find_map(|(name, connector)| match connector {
        Connector::Mail(there)
            if there.user.eq_ignore_ascii_case(&user)
                && there.imap.host.eq_ignore_ascii_case(&imap.host) =>
        {
            Some((name, there.smtp.is_some()))
        }
        _ => None,
    });
    if let Some((name, sends)) = there {
        let rights = match (asked.sends, sends) {
            (false, _) => "",
            (true, true) => ", and there for mail.draft and mail.send",
            (true, false) => {
                ". It only reads: to answer mail your owner adds its smtp server in \
                 connectors.json"
            }
        };
        return Err(format!(
            "That mailbox is connected already, as {name}. Ask for a watch on it, or for the read \
             {name}.mail, with {}{rights}",
            character::TOOL
        ));
    }
    let name = name_of(repo, &asked.address).ok_or("Remove some connectors first")?;
    let secret = working::free_secret(repo, secrets, &format!("{name}-password"));
    let secret = secret.ok_or("Remove some connectors first")?;
    let shown = |host: &str, port: u16, how: &str| format!("{host}:{port} {how}");
    let with = |tls: bool, starttls: bool| match (tls, starttls) {
        (true, false) => "with TLS",
        (true, true) => "with STARTTLS",
        (false, _) => "without TLS, as it is on the host's own machine",
    };
    let server = |host: &str, port: Option<u16>, tls: bool, starttls: bool| {
        let mut it = json!({ "host": host });
        if let Some(port) = port {
            it["port"] = json!(port);
        }
        if !tls {
            it["tls"] = json!(false);
        }
        if starttls {
            it["starttls"] = json!(true);
        }
        it
    };
    let mut connection = json!({
        "type": "mail", "imap": server(&imap.host, imap.port, imap.tls, false), "user": user,
        "address": asked.address, "password": { "secret": secret },
    });
    if let Some(smtp) = &smtp {
        connection["smtp"] = server(&smtp.host, smtp.port, smtp.tls, smtp.starttls);
    }
    let mailbox = mailbox_of(&connection).map_err(|error| format!("{error:#}"))?;
    connectors::check_mailbox(&name, &mailbox).map_err(|why| format!("{why:#}"))?;
    let gives: &[&str] = if asked.sends { &["mail.draft", "mail.send"] } else { &[] };
    Ok(json!({
        "option": working::YES, "action": ACTION, "effect": Effect::Change, "bot": bot.id,
        "bot_name": bot.config.name, "name": name, "title": asked.address, "user": user,
        "reads_at": shown(&imap.host, imap.port(), with(imap.tls, false)),
        "sends_at": smtp.map(|it| shown(&it.host, it.port(), with(it.tls, it.starttls))),
        "sends": asked.sends, "found": found, "help": help,
        "connection": connection, "gives": gives,
        "commits": { "bots": repo.commit }, "valid_until": rfc3339(now + working::VALID),
    }))
}

/// A connector's name for `address` that none has: the part before the `@`, as far as it can be.
fn name_of(repo: &Repo, address: &str) -> Option<String> {
    let own = address.split('@').next().unwrap_or_default();
    let own: String =
        own.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    let own: String = own.trim_matches('-').chars().take(NAME_MAX).collect();
    let free = |name: &String| {
        connectors::is_name(name)
            && !connectors::RESERVED.contains(&name.as_str())
            && !repo.connectors.contains_key(name)
    };
    let names = (1..100).flat_map(|n| {
        let end = if n == 1 { String::new() } else { format!("-{n}") };
        [format!("{}{end}", own.trim_end_matches('-')), format!("mail{end}")]
    });
    names.into_iter().find(free)
}

fn mailbox_of(connection: &Value) -> Result<Mailbox> {
    let mut fields = connection.clone();
    if let Some(fields) = fields.as_object_mut() {
        fields.remove("type");
    }
    Ok(serde_json::from_value(fields)?)
}

/// The mailbox a form connects, read back from its `body`.
pub fn of(body: &Value) -> Result<Mailbox> {
    mailbox_of(&body["connection"])
}

/// The password as the owner typed it, without the space around it; `Err` says why it is none.
pub fn checked_password(typed: Option<&str>) -> Result<String, String> {
    let password = typed.unwrap_or_default().trim();
    if password.is_empty() {
        return Err("The form needs the password of this mailbox.".into());
    }
    if password.len() > 1_024 || password.chars().any(char::is_control) {
        return Err("That is no password: it is one line.".into());
    }
    Ok(password.to_string())
}

/// How signing in came out; what it says is for the owner.
#[derive(Debug, PartialEq, Eq)]
pub enum Tried {
    Works,
    /// A server does not take the password.
    Refused(Why),
    /// A server gives no answer, or not one the host can go on with.
    Silent(Why),
}

/// Signs in to `mailbox` with `password`, at the server it `sends` through too. It reads no mail
/// and sends none.
pub async fn try_it(mailbox: &Mailbox, password: &str, sends: bool) -> Tried {
    let reading = async {
        let mut session = match imap::login_with(mailbox, password).await? {
            Ok(session) => session,
            Err(why) => return Ok(Err(why)),
        };
        imap::within(session.select(&mailbox.folder)).await??;
        let _ = imap::within(session.logout()).await;
        Ok::<_, anyhow::Error>(Ok(()))
    };
    let out = mailbox.smtp.as_ref().filter(|_| sends);
    let sending = async {
        let Some(smtp) = out else { return Ok(Ok(())) };
        let from = mailbox.address.as_deref().unwrap_or(&mailbox.user);
        sending::signs_in(smtp, &mailbox.user, password, from, ANSWER_WITHIN).await
    };
    let (read, sent) = tokio::join!(
        tokio::time::timeout(TRY_WITHIN, reading),
        tokio::time::timeout(TRY_WITHIN, sending)
    );
    let (imap, user) = (&mailbox.imap.host, &mailbox.user);
    let clipped = |why: &str| clip(why.trim(), 300);
    let silent = |host: &str, error: Option<anyhow::Error>| {
        let (why, plain) = match &error {
            Some(error) => (clipped(&format!("{error:#}")), in_words(error.as_ref())),
            None => ("it took too long".to_string(), "no answer came in time"),
        };
        let full = format!("The host can't sign in at {host} now. Nothing is kept. ({why})");
        Tried::Silent(Why { full, plain: format!("at its server, {plain}") })
    };
    match read {
        Ok(Ok(Ok(()))) => {}
        Ok(Ok(Err(why))) => {
            let full = format!(
                "{imap} does not take this password for {user}. Check it and try again. ({})",
                clipped(&why)
            );
            let plain = "its server does not take the password".into();
            return Tried::Refused(Why { full, plain });
        }
        Ok(Err(error)) => return silent(imap, Some(error)),
        Err(_) => return silent(imap, None),
    }
    let smtp = out.map(|out| out.host.as_str()).unwrap_or_default();
    match sent {
        Ok(Ok(Ok(()))) => Tried::Works,
        Ok(Ok(Err(why))) => {
            let full = format!(
                "{imap} takes this password, but {smtp}, which the replies go out through, does \
                 not. Nothing is kept. ({})",
                clipped(&why)
            );
            let plain = "the server that sends its mail does not take the password, though the \
                         one it is read at does";
            Tried::Refused(Why { full, plain: plain.into() })
        }
        Ok(Err(error)) => silent(smtp, Some(error)),
        Err(_) => silent(smtp, None),
    }
}

/// What the bot is told of its new mailbox.
pub fn told(body: &Value, proposal: &str) -> Value {
    json!({ "approved": proposal, "connected": body["name"], "mailbox": body["title"],
            "events": ["mail.received"], "actions": body["gives"],
            "reads": [format!("{}.mail", body["name"].as_str().unwrap_or_default())],
            "next": "None of its mail reaches you yet. Ask with propose_self for what you need: a \
                     watch on it to be woken by new mail, the read to look through the mail that \
                     is there." })
}

#[cfg(test)]
#[path = "mailbox_tests.rs"]
mod tests;
