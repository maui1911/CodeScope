//! The action catalog: `actions.json`, read strictly, the input a bot gives an action checked and
//! resolved to the argv its runner will execute, and the policy that says whether a bot may run it
//! by itself, must ask, or may not. See `docs/bots/README.md` §5.4.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::config::BotConfig;
use crate::connection::{self, Connection, Filled};
use crate::connectors::Connector;
use crate::reads::{self, Slot};
use crate::time::{Millis, parse_duration};

const ID_MAX: usize = 64;
const DESCRIPTION_MAX: usize = 300;
const VALUE_MAX: usize = 256;
/// The longest free text an input takes, in bytes: a reply, never a command.
pub const TEXT_MAX: usize = 32 * 1024;
/// The mail connector's own action: a reply saved as the case's draft.
pub const MAIL_DRAFT: &str = "mail.draft";
/// The mail connector's own action: the case's draft sent, once the owner approved its message.
pub const MAIL_SEND: &str = "mail.send";
/// FreeScout's own action: an internal note on the case's conversation.
pub const TICKET_NOTE: &str = "ticket.note";
/// FreeScout's own action: a reply on the case's conversation, which FreeScout mails out.
pub const TICKET_REPLY: &str = "ticket.reply";
/// The board's action, which files an issue and puts it on the board in *Todo*.
pub const BOARD_FILE: &str = "board.file";
/// The longest line a one-line input takes, in characters: a title.
pub const LINE_MAX: usize = 200;
const VERIFY_READINGS_MAX: u32 = 20;

/// How far an action reaches, from least to most.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Effect {
    /// Changes nothing: a probe, a status query.
    Read,
    /// A message to the owner.
    Notify,
    /// Changes a system the owner runs, and can be undone.
    Change,
    /// Speaks to someone outside, in the owner's name.
    Outward,
    /// Cannot be undone.
    Irreversible,
}

/// Whether a bot may run an action by itself, must ask, or may not.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Policy {
    /// `act` runs it.
    Auto,
    /// `propose` puts it on an ask; it runs on the owner's approval.
    Ask,
    /// Never runs.
    Never,
}

impl Policy {
    fn name(self) -> &'static str {
        match self {
            Policy::Auto => "auto",
            Policy::Ask => "ask",
            Policy::Never => "never",
        }
    }
}

/// What one input of an action takes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Input {
    /// A host name that one of the action's `hosts` patterns matches.
    Host,
    /// A container name: `[a-z0-9][a-z0-9_.-]*`.
    Container,
    /// A systemd unit name.
    Unit,
    /// One of these words, exactly.
    OneOf(Vec<String>),
    /// Free text of several lines, such as a reply. Only the host's own actions take it, and
    /// never as a word of a command.
    Text,
    /// One line of free text, such as a title; as `Text`, only for the host's own actions.
    Line,
    /// A number, `1234.56`, of 15 digits at most, so it stays itself as JSON.
    Number,
    /// A day, `2026-12-31`.
    Date,
    /// `yes` or `no`.
    YesNo,
    /// One of these, which may be left out.
    Optional(Box<Input>),
}

/// Checks `value` as free text of several lines, as a draft's; `Err` says why it does not fit.
pub fn check_text(value: &str) -> std::result::Result<(), String> {
    Input::Text.check(value, &[])
}

impl Input {
    /// Checks `value` against the input's type; `Err` says why it does not fit.
    fn check(&self, value: &str, hosts: &[String]) -> std::result::Result<(), String> {
        if let Input::Optional(of) = self {
            return of.check(value, hosts).map_err(|why| format!("{why}; it may be left out"));
        }
        if value.trim().is_empty() {
            return Err("is empty".into());
        }
        match self {
            Input::Number if !is_number(value) => {
                return Err("is no number like 1234.56, of 15 digits at most".into());
            }
            Input::Date if value.len() != 10 || value.parse::<jiff::civil::Date>().is_err() => {
                return Err("is no day like 2026-12-31".into());
            }
            Input::YesNo if !matches!(value, "yes" | "no") => {
                return Err("is not yes or no".into());
            }
            Input::Number | Input::Date | Input::YesNo => return Ok(()),
            _ => {}
        }
        if *self == Input::Text {
            if value.len() > TEXT_MAX {
                return Err(format!("is longer than {} KiB", TEXT_MAX / 1024));
            }
            if value.chars().any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t')) {
                return Err("holds a control character other than a line break or a tab".into());
            }
            return Ok(());
        }
        if *self == Input::Line {
            if value.chars().count() > LINE_MAX {
                return Err(format!("is longer than {LINE_MAX} characters"));
            }
            if value.chars().any(char::is_control) {
                return Err("is more than one line, or holds a control character".into());
            }
            return Ok(());
        }
        if value.starts_with('-') {
            return Err("starts with '-', so it would be read as a flag".into());
        }
        if value.len() > VALUE_MAX || value.chars().any(char::is_control) {
            return Err("is too long or holds a control character".into());
        }
        let none = crate::config::BotReach::default();
        match self {
            Input::Host => {
                // A host name alone: `web-1:db-1` or `web-*` would match `web-*` as text, and
                // Ansible reads either as a pattern of several hosts.
                if !reads::is_host_name(value) {
                    return Err("is not a host name in lower case".into());
                }
                if hosts.iter().any(|pattern| reads::host_matches(pattern, value)) {
                    Ok(())
                } else {
                    Err(format!("is not a host this action's hosts ({}) name", hosts.join(", ")))
                }
            }
            Input::Container => Slot::Container.check(value, &none),
            Input::Unit => Slot::Unit.check(value, &none),
            // Checked above, before the rules for a word of a command.
            Input::Text
            | Input::Line
            | Input::Number
            | Input::Date
            | Input::YesNo
            | Input::Optional(_) => Ok(()),
            Input::OneOf(words) => {
                if words.iter().any(|word| word == value) {
                    Ok(())
                } else {
                    Err(format!("is not one of {}", words.join(", ")))
                }
            }
        }
    }
}

fn is_number(value: &str) -> bool {
    let digits = value.strip_prefix('-').unwrap_or(value);
    let (whole, part) = digits.split_once('.').unwrap_or((digits, "0"));
    let all = |text: &str| !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
    all(whole)
        && all(part)
        && (whole == "0" || !whole.starts_with('0'))
        && value.bytes().filter(u8::is_ascii_digit).count() <= 15
}

/// One word of a runner's template: the same text every time, or an input's value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Word {
    /// This text.
    Literal(String),
    /// The value of this input.
    Input(String),
}

/// How an action runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Runner {
    /// Over SSH to `bot-actor` on the server, which builds `argv` from its own copy of the template
    /// and runs it without a shell.
    SshExec {
        /// The server.
        host: Word,
        /// The command, the program first.
        argv: Vec<Word>,
    },
    /// `ansible-playbook`, from a repository the host pinned at a commit.
    Ansible {
        /// The repository's name.
        repo: String,
        /// The playbook, a path inside the repository.
        playbook: String,
        /// The words after the playbook.
        args: Vec<Word>,
        /// Whether a check-mode run comes first, its diff on the proposal.
        check_first: bool,
    },
    /// The host's own mail connector, on the mailbox the case's thread came in on.
    Mail {
        /// What it does there.
        op: MailOp,
    },
    /// The host's own FreeScout connector, on the case's conversation.
    FreeScout {
        /// What it posts there.
        op: TicketOp,
    },
    /// The host's own board: an issue filed in a repository of `connectors.json`'s board.
    Board,
    /// A request of a connection, a service with an HTTP API.
    Api {
        /// The connection's name in `connectors.json`.
        connector: String,
        /// The connection.
        connection: Box<Connection>,
        /// The request.
        request: Box<connection::Request>,
    },
    /// A look through a connected mailbox, which changes nothing in it.
    Mailbox {
        /// The mailbox's name in `connectors.json`.
        connector: String,
        /// The mailbox.
        mailbox: Box<crate::connectors::Mailbox>,
    },
}

/// What the mail runner does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MailOp {
    /// Saves a reply to the thread as the case's draft, with a copy in the Drafts folder.
    Draft,
    /// Sends the case's draft over SMTP, with a copy in the Sent folder.
    Send,
}

/// What `ticket.note` and `ticket.reply` post on the case's conversation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TicketOp {
    /// An internal note, which never leaves FreeScout.
    Note,
    /// A reply, which FreeScout mails to the customer.
    Reply,
}

impl Runner {
    /// Its `kind` in `actions.json`.
    pub fn kind(&self) -> &'static str {
        match self {
            Runner::SshExec { .. } => "ssh-exec",
            Runner::Ansible { .. } => "ansible",
            Runner::Mail { .. } => "mail",
            Runner::FreeScout { .. } => "freescout",
            Runner::Board => "board",
            Runner::Api { .. } => "api",
            Runner::Mailbox { .. } => "mailbox",
        }
    }
}

/// When and how the host checks that an action held.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verify {
    /// The probe: `<connector>.monitor.status`.
    pub probe: String,
    /// What it probes: the case's subject.
    pub of: String,
    /// How long after the action the first reading is taken.
    pub first_after: Millis,
    /// How many readings follow the first.
    pub then: u32,
    /// How far apart they are.
    pub every: Millis,
}

/// One action from `actions.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Action {
    /// What a bot's `actions` calls it.
    pub id: String,
    /// One line on what it does; the bot is told it.
    pub description: String,
    /// How it runs.
    pub runner: Runner,
    /// Its inputs, by name.
    pub input: BTreeMap<String, Input>,
    /// Where a `host` input may point.
    pub hosts: Vec<String>,
    /// How far it reaches.
    pub effect: Effect,
    /// The policy when no rule matches.
    pub default: Policy,
    /// Narrower policies, the first whose inputs all match winning.
    pub rules: Vec<Rule>,
    /// How the host checks it held.
    pub verify: Option<Verify>,
    /// Whether running it twice is the same as once, so the host may retry it by itself.
    pub idempotent: bool,
    /// Whether `auto` holds on a tainted case too.
    pub auto_when_tainted: bool,
}

/// A narrower policy: `policy` when every named input has one of the given values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rule {
    /// Input name to the values that match.
    pub when: BTreeMap<String, Vec<String>>,
    /// The policy then.
    pub policy: Policy,
}

/// An action's input, checked, and what its runner will execute.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Resolved {
    /// The action.
    pub action: String,
    /// Every input's value.
    pub input: BTreeMap<String, String>,
    /// The server, for `ssh-exec`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    /// The command the runner executes, the program first.
    pub argv: Vec<String>,
    /// The request, for a connection's.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request: Option<Filled>,
}

/// Whether a bot may run an action, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decision {
    /// The policy that holds.
    pub policy: Policy,
    /// Where it comes from, in a line the bot and the owner can read.
    pub why: String,
}

impl Action {
    /// Checks a bot's `input` and resolves the argv; `Err` says what is wrong, for the bot.
    pub fn resolve(&self, input: &Value) -> std::result::Result<Resolved, String> {
        let Some(given) = input.as_object() else {
            return Err(format!("{}'s input is an object of strings", self.id));
        };
        let mut values = BTreeMap::new();
        for (name, value) in given {
            let Some(kind) = self.input.get(name) else {
                return Err(format!(
                    "{} takes no input {:?}; it takes {}",
                    self.id,
                    reads::clip(name, 40),
                    self.input_names()
                ));
            };
            let Some(text) = value.as_str() else {
                return Err(format!("{}'s input {name} is a string", self.id));
            };
            kind.check(text, &self.hosts)
                .map_err(|why| {
                    format!("{}'s input {name}: {:?} {why}", self.id, reads::clip(text, 80))
                })?;
            values.insert(name.clone(), text.to_string());
        }
        let needed = self.input.iter().filter(|(_, kind)| !matches!(kind, Input::Optional(_)));
        if let Some((missing, _)) = needed.into_iter().find(|(n, _)| !values.contains_key(*n)) {
            return Err(format!(
                "{} needs input {missing}; it takes {}",
                self.id,
                self.input_names()
            ));
        }
        let fill = |word: &Word| match word {
            Word::Literal(text) => text.clone(),
            Word::Input(name) => values[name].clone(),
        };
        let (host, argv) = match &self.runner {
            Runner::SshExec { host, argv } => (Some(fill(host)), argv.iter().map(fill).collect()),
            Runner::Ansible { playbook, args, .. } => {
                let mut argv = vec!["ansible-playbook".to_string(), playbook.clone()];
                argv.extend(args.iter().map(fill));
                (None, argv)
            }
            Runner::Mail { .. }
            | Runner::FreeScout { .. }
            | Runner::Board
            | Runner::Api { .. }
            | Runner::Mailbox { .. } => (None, Vec::new()),
        };
        let request = match &self.runner {
            Runner::Api { connection, request, .. } => {
                let odd = values.iter().find(|(_, text)| {
                    text.chars().any(codescope_bots_proto::hides)
                });
                if let Some((name, _)) = odd {
                    return Err(format!(
                        "{}'s input {name} holds a character that draws nothing or turns the \
                         text around it, so its owner can't see what goes out",
                        self.id
                    ));
                }
                let filled = request.fill(connection, &values);
                Some(filled.map_err(|why| format!("{}: {why}", self.id))?)
            }
            _ => None,
        };
        Ok(Resolved {
            action: self.id.clone(),
            input: values,
            host,
            argv,
            request,
        })
    }

    /// One line for the bot: what it does, how far it reaches, what it takes, and its policy.
    pub fn summary(&self) -> String {
        let mut line = if self.description.is_empty() {
            String::new()
        } else {
            format!("{} ", self.description)
        };
        let effect = serde_json::to_value(self.effect).unwrap_or_default();
        line.push_str(&format!(
            "(effect {}; input {}",
            effect.as_str().unwrap_or_default(),
            self.takes()
        ));
        line.push_str(&format!("; policy {}", self.default.name()));
        if self.default == Policy::Auto && self.auto_when_tainted {
            line.push_str(", on a case with outside text too");
        }
        if !self.rules.is_empty() {
            line.push_str(", narrower for some inputs");
        }
        line.push(')');
        line
    }

    /// Its inputs, and what each takes where its name does not say.
    pub fn takes(&self) -> String {
        let mut line = self.input_names();
        if !self.hosts.is_empty() {
            line.push_str(&format!("; host one of {}", self.hosts.join(", ")));
        }
        for (name, kind) in &self.input {
            let (kind, optional) = match kind {
                Input::Optional(kind) => (&**kind, ", or left out"),
                kind => (kind, ""),
            };
            let takes = match kind {
                Input::OneOf(words) => format!("one of {}", words.join(", ")),
                Input::Text => "free text".to_string(),
                Input::Line => "one line".to_string(),
                Input::Number => "a number like 1234.56".to_string(),
                Input::Date => "a day like 2026-12-31".to_string(),
                Input::YesNo => "yes or no".to_string(),
                _ => continue,
            };
            line.push_str(&format!("; {name} {takes}{optional}"));
        }
        line
    }

    fn input_names(&self) -> String {
        if self.input.is_empty() {
            "none".into()
        } else {
            self.input.keys().cloned().collect::<Vec<_>>().join(", ")
        }
    }
}

/// Whether `bot` may run `resolved` of `action` on a case, tainted or not. A bot runs only the
/// actions its `bot.json` lists; on a tainted case `auto` holds only for an action that says
/// `auto_when_tainted`, and is `ask` otherwise.
pub fn decide(bot: &BotConfig, action: &Action, resolved: &Resolved, tainted: bool) -> Decision {
    if !bot.actions.contains(&action.id) {
        return Decision {
            policy: Policy::Never,
            why: format!("{}'s bot.json does not list {}", bot.name, action.id),
        };
    }
    let matched = action.rules.iter().enumerate().find(|(_, rule)| {
        rule.when.iter().all(|(name, values)| {
            resolved.input.get(name).is_some_and(|value| values.contains(value))
        })
    });
    let (policy, from) = match matched {
        Some((index, rule)) => (
            rule.policy,
            format!("actions.json: {}'s rule {}", action.id, index + 1),
        ),
        None => (action.default, format!("actions.json: {}'s default", action.id)),
    };
    if policy == Policy::Auto && tainted && !action.auto_when_tainted {
        return Decision {
            policy: Policy::Ask,
            why: format!("{from} is auto, but this case has outside text in it, so it asks"),
        };
    }
    Decision {
        policy,
        why: format!("{from} is {}", policy.name()),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawAction {
    id: String,
    #[serde(default)]
    description: String,
    runner: RawRunner,
    #[serde(default)]
    input: BTreeMap<String, RawInput>,
    #[serde(default)]
    hosts: Vec<String>,
    effect: Effect,
    policy: RawPolicy,
    #[serde(default)]
    verify: Option<RawVerify>,
    #[serde(default)]
    idempotent: bool,
    #[serde(default)]
    auto_when_tainted: bool,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
enum RawRunner {
    SshExec {
        host: String,
        argv: Vec<String>,
    },
    Ansible {
        repo: String,
        playbook: String,
        #[serde(default)]
        args: Vec<String>,
        #[serde(default = "yes")]
        check_first: bool,
    },
}

fn yes() -> bool {
    true
}

#[derive(Deserialize)]
#[serde(untagged)]
enum RawInput {
    Named(String),
    OneOf(OneOf),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OneOf {
    one_of: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawPolicy {
    default: Policy,
    #[serde(default)]
    rules: Vec<RawRule>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawRule {
    when: BTreeMap<String, OneOrMany>,
    policy: Policy,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum OneOrMany {
    One(String),
    Many(Vec<String>),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawVerify {
    probe: String,
    of: String,
    first_after: String,
    #[serde(default)]
    then: u32,
    #[serde(default)]
    every: Option<String>,
}

/// Reads `actions.json`, if the repo has one; the first problem fails it, naming the action.
pub fn load(
    root: &Path,
    connectors: &BTreeMap<String, Connector>,
) -> Result<BTreeMap<String, Action>> {
    let mut actions: BTreeMap<String, Action> = BTreeMap::new();
    let builtin = builtin(connectors);
    if root.join("actions.json").exists() {
        let raw: Vec<RawAction> = crate::config::read_json(root, "actions.json")?;
        for action in raw {
            if let Some(own) = builtin.iter().find(|own| own.id == action.id) {
                bail!(
                    "actions.json: action {:?} is the {} connector's own; a bot lists it in \
                     bot.json without declaring it",
                    action.id,
                    own.runner.kind()
                );
            }
            let at = format!("actions.json: action {:?}", reads::clip(&action.id, ID_MAX));
            let id = action.id.clone();
            let action = check(action, connectors).map_err(|why| anyhow::anyhow!("{at}: {why}"))?;
            if actions.insert(id, action).is_some() {
                bail!("{at} appears twice");
            }
        }
    }
    for action in builtin {
        let id = action.id.clone();
        // Each of these names is read as the host's own action wherever a proposal is shown.
        let own = [MAIL_DRAFT, MAIL_SEND, TICKET_NOTE, TICKET_REPLY, BOARD_FILE];
        if matches!(action.runner, Runner::Api { .. }) && own.contains(&id.as_str()) {
            bail!("connectors.json: {id} is the host's own action; give the connection or its \
                   request another name");
        }
        actions.insert(id, action);
    }
    Ok(actions)
}

/// The actions the host's own connectors bring: `mail.draft` and `mail.send` when
/// `connectors.json` has a mailbox, `ticket.note` and `ticket.reply` when it has a FreeScout,
/// and each request of a connection that changes something.
pub fn builtin(connectors: &BTreeMap<String, Connector>) -> Vec<Action> {
    let mut actions = Vec::new();
    if connectors.values().any(|c| matches!(c, Connector::Mail(_))) {
        actions.extend(mail_actions());
    }
    if connectors.values().any(|c| matches!(c, Connector::FreeScout(_))) {
        actions.extend(ticket_actions());
    }
    actions.extend(connection::changes(connectors));
    let boards = connectors.values().filter_map(|c| match c {
        Connector::Board(board) => Some(board),
        _ => None,
    });
    let repos: Vec<String> = boards.flat_map(|board| board.repos.keys().cloned()).collect();
    if !repos.is_empty() {
        actions.push(board_action(repos));
    }
    actions
}

fn board_action(repos: Vec<String>) -> Action {
    Action {
        id: BOARD_FILE.to_string(),
        description: "Files an issue with title and text, the case's evidence, in one of the \
                      private repositories of the board, as the host's own account, and puts it \
                      on the board in Todo. Moving it on is the owner's."
            .to_string(),
        runner: Runner::Board,
        input: BTreeMap::from([
            ("repo".to_string(), Input::OneOf(repos)),
            ("title".to_string(), Input::Line),
            ("text".to_string(), Input::Text),
        ]),
        hosts: Vec::new(),
        effect: Effect::Change,
        default: Policy::Auto,
        rules: Vec::new(),
        verify: None,
        idempotent: true,
        auto_when_tainted: true,
    }
}

fn ticket_actions() -> [Action; 2] {
    let text = || BTreeMap::from([("text".to_string(), Input::Text)]);
    let note = Action {
        id: TICKET_NOTE.to_string(),
        description: "Adds text as an internal note to the case's FreeScout conversation, posted \
                      as the host's own user. The customer never sees it."
            .to_string(),
        runner: Runner::FreeScout { op: TicketOp::Note },
        input: text(),
        hosts: Vec::new(),
        effect: Effect::Change,
        default: Policy::Auto,
        rules: Vec::new(),
        verify: None,
        idempotent: true,
        auto_when_tainted: true,
    };
    let reply = Action {
        id: TICKET_REPLY.to_string(),
        description: "Posts text as a reply on the case's FreeScout conversation, which FreeScout \
                      mails to the customer, once the owner approved the text."
            .to_string(),
        runner: Runner::FreeScout { op: TicketOp::Reply },
        input: text(),
        hosts: Vec::new(),
        effect: Effect::Outward,
        default: Policy::Ask,
        rules: Vec::new(),
        verify: None,
        idempotent: false,
        auto_when_tainted: false,
    };
    [note, reply]
}

fn mail_actions() -> [Action; 2] {
    let draft = Action {
        id: MAIL_DRAFT.to_string(),
        description: "Saves text as the reply to the case's mail thread: the case's draft, \
                      replacing the one before, with a copy in the mailbox's Drafts folder. \
                      Nothing is sent: a draft goes out only by a proposal of mail.send that \
                      the owner approves, as it stands. So save it whole: when you miss \
                      something for it, such as a price, ask the owner first."
            .to_string(),
        runner: Runner::Mail { op: MailOp::Draft },
        input: BTreeMap::from([("text".to_string(), Input::Text)]),
        hosts: Vec::new(),
        effect: Effect::Change,
        default: Policy::Auto,
        rules: Vec::new(),
        verify: None,
        idempotent: true,
        auto_when_tainted: true,
    };
    let send = Action {
        id: MAIL_SEND.to_string(),
        description: "Sends the case's draft, the reply its last mail.draft saved, to the address \
                      it shows, once the owner approved the whole message. A copy goes to the \
                      mailbox's Sent folder."
            .to_string(),
        runner: Runner::Mail { op: MailOp::Send },
        input: BTreeMap::new(),
        hosts: Vec::new(),
        effect: Effect::Outward,
        default: Policy::Ask,
        rules: Vec::new(),
        verify: None,
        idempotent: false,
        auto_when_tainted: false,
    };
    [draft, send]
}

fn is_action_id(id: &str) -> bool {
    let first = id.bytes().next();
    first.is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        && id.len() <= ID_MAX
        && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b".-".contains(&b))
}

/// Whether `name` names an input: lowercase letters, digits and `_`, starting with a letter.
pub(crate) fn is_input_name(name: &str) -> bool {
    name.bytes().next().is_some_and(|b| b.is_ascii_lowercase())
        && name.len() <= 32
        && name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

fn check(
    raw: RawAction,
    connectors: &BTreeMap<String, Connector>,
) -> std::result::Result<Action, String> {
    if !is_action_id(&raw.id) {
        return Err(format!(
            "an id takes lowercase letters, digits, '.' and '-', starts with a letter or digit, \
             and is {ID_MAX} characters at most"
        ));
    }
    if raw.description.len() > DESCRIPTION_MAX || raw.description.chars().any(char::is_control) {
        return Err(format!("description is one line of {DESCRIPTION_MAX} characters at most"));
    }
    let mut input = BTreeMap::new();
    for (name, kind) in raw.input {
        if !is_input_name(&name) {
            return Err(format!(
                "input {name:?}: a name takes lowercase letters, digits and '_', starting \
                 with a letter"
            ));
        }
        let kind = match kind {
            RawInput::Named(named) => match named.as_str() {
                "host" => Input::Host,
                "container" => Input::Container,
                "unit" => Input::Unit,
                other => {
                    return Err(format!(
                        "input {name}: {other:?} is no input type; one is host, container, unit \
                         or {{\"one_of\": [...]}}"
                    ));
                }
            },
            RawInput::OneOf(OneOf { one_of }) => {
                if one_of.is_empty() {
                    return Err(format!("input {name}: one_of names no word"));
                }
                if let Some(bad) = one_of.iter().find(|word| !is_plain_word(word)) {
                    return Err(format!(
                        "input {name}: {bad:?} is no plain word; one_of takes letters, digits and \
                         ._/:=@%+,- only, not starting with '-'"
                    ));
                }
                Input::OneOf(one_of)
            }
        };
        input.insert(name, kind);
    }
    if let Some(bad) = raw.hosts.iter().find(|p| !reads::is_host_pattern(p)) {
        return Err(format!(
            "hosts holds {bad:?}; a host pattern is a lowercase name whose first label alone may \
             hold * or ?"
        ));
    }
    let takes_host = input.values().any(|kind| *kind == Input::Host);
    if takes_host && raw.hosts.is_empty() {
        return Err("an input of type host needs hosts: the patterns it may take".into());
    }
    if !takes_host && !raw.hosts.is_empty() {
        return Err("hosts is for an input of type host, and the action has none".into());
    }
    let word = |text: &str| -> std::result::Result<Word, String> {
        if let Some(name) = text.strip_prefix('{').and_then(|t| t.strip_suffix('}')) {
            return if input.contains_key(name) {
                Ok(Word::Input(name.to_string()))
            } else {
                Err(format!("{text} names no input of this action"))
            };
        }
        if text.is_empty() || text.contains(['{', '}']) || text.chars().any(char::is_control) {
            return Err(format!(
                "{text:?} is no word: a word is plain text or exactly one {{input}}"
            ));
        }
        Ok(Word::Literal(text.to_string()))
    };
    let words = |texts: &[String]| {
        texts
            .iter()
            .map(|t| word(t))
            .collect::<std::result::Result<Vec<_>, _>>()
    };
    let runner = match raw.runner {
        RawRunner::SshExec { host, argv } => {
            let host = word(&host)?;
            match &host {
                Word::Input(name) if input[name] != Input::Host => {
                    return Err(format!(
                        "runner.host takes an input of type host, and {name} is not"
                    ));
                }
                Word::Literal(name)
                    if !reads::is_host_pattern(name) || name.contains(['*', '?']) =>
                {
                    return Err(format!("runner.host {name:?} is no host name"));
                }
                _ => {}
            }
            let argv = words(&argv)?;
            match argv.first() {
                None => return Err("runner.argv has no words".into()),
                Some(Word::Input(_)) => {
                    return Err(
                        "runner.argv starts with an input; the program is always fixed".into(),
                    );
                }
                Some(Word::Literal(_)) => {}
            }
            Runner::SshExec { host, argv }
        }
        RawRunner::Ansible {
            repo,
            playbook,
            args,
            check_first,
        } => {
            if !crate::config::is_repo_name(&repo) {
                return Err(format!("runner.repo {repo:?} is no repository name"));
            }
            let inside = reads::resolve(&format!("/r/{playbook}"))
                .is_some_and(|p| reads::inside(&p, "/r"));
            let yaml = playbook.ends_with(".yml") || playbook.ends_with(".yaml");
            if playbook.is_empty()
                || playbook.starts_with('/')
                || !inside
                || playbook.contains('{')
                || !yaml
            {
                return Err(format!(
                    "runner.playbook {playbook:?} is no .yml or .yaml path inside the \
                     repository"
                ));
            }
            Runner::Ansible {
                repo,
                playbook,
                args: words(&args)?,
                check_first,
            }
        }
    };
    let used: Vec<&String> = match &runner {
        Runner::SshExec { host, argv } => {
            std::iter::once(host).chain(argv).filter_map(input_of).collect()
        }
        Runner::Ansible { args, .. } => args.iter().filter_map(input_of).collect(),
        Runner::Mail { .. }
        | Runner::FreeScout { .. }
        | Runner::Board
        | Runner::Api { .. }
        | Runner::Mailbox { .. } => Vec::new(),
    };
    if let Some(unused) = input.keys().find(|name| !used.contains(name)) {
        return Err(format!("input {unused} is never used by the runner"));
    }
    let mut rules = Vec::new();
    for (index, rule) in raw.policy.rules.into_iter().enumerate() {
        let at = format!("policy.rules[{}]", index + 1);
        if rule.when.is_empty() {
            return Err(format!("{at}: when names no input; that is policy.default"));
        }
        let mut when = BTreeMap::new();
        for (name, values) in rule.when {
            let Some(kind) = input.get(&name) else {
                return Err(format!("{at}: when names {name:?}, which is no input"));
            };
            let values = match values {
                OneOrMany::One(value) => vec![value],
                OneOrMany::Many(values) => values,
            };
            if values.is_empty() {
                return Err(format!("{at}: when.{name} names no value"));
            }
            for value in &values {
                kind.check(value, &raw.hosts)
                    .map_err(|why| format!("{at}: when.{name} {value:?} {why}"))?;
            }
            when.insert(name, values);
        }
        rules.push(Rule {
            when,
            policy: rule.policy,
        });
    }
    let mut policies =
        std::iter::once(raw.policy.default).chain(rules.iter().map(|rule| rule.policy));
    let auto = policies.any(|policy| policy == Policy::Auto);
    if raw.effect == Effect::Irreversible && auto {
        return Err("an irreversible action never runs by itself: its policy has no auto".into());
    }
    if raw.auto_when_tainted && raw.effect > Effect::Change {
        return Err(
            "auto_when_tainted is for what the owner reads before it goes anywhere, so not for an \
             outward or irreversible action"
                .into(),
        );
    }
    let verify = raw.verify.map(|verify| check_verify(verify, connectors)).transpose()?;
    Ok(Action {
        id: raw.id,
        description: raw.description,
        runner,
        input,
        hosts: raw.hosts,
        effect: raw.effect,
        default: raw.policy.default,
        rules,
        verify,
        idempotent: raw.idempotent,
        auto_when_tainted: raw.auto_when_tainted,
    })
}

fn input_of(word: &Word) -> Option<&String> {
    match word {
        Word::Input(name) => Some(name),
        Word::Literal(_) => None,
    }
}

fn is_plain_word(word: &str) -> bool {
    !word.is_empty()
        && !word.starts_with('-')
        && word.len() <= VALUE_MAX
        && word.chars().all(reads::is_plain)
}

fn check_verify(
    raw: RawVerify,
    connectors: &BTreeMap<String, Connector>,
) -> std::result::Result<Verify, String> {
    let connector = raw.probe.strip_suffix(".monitor.status");
    match connector.and_then(|name| connectors.get(name).map(|c| (name, c))) {
        Some((_, Connector::Kuma(_))) => {}
        Some((name, _)) => {
            return Err(format!("verify.probe: connector {name} has no monitor.status"));
        }
        None => {
            return Err(format!(
                "verify.probe {:?} is no probe; one is <connector>.monitor.status, of a kuma \
                 connector in connectors.json",
                reads::clip(&raw.probe, 80)
            ));
        }
    }
    if raw.of != "case.subject" {
        return Err(format!(
            "verify.of {:?}: a probe reads the case's subject, case.subject",
            raw.of
        ));
    }
    let duration = |field: &str, text: &str| {
        parse_duration(text)
            .filter(|millis| *millis > 0)
            .ok_or_else(|| format!("verify.{field} {text:?} is no duration like 60s or 3m"))
    };
    let first_after = duration("first_after", &raw.first_after)?;
    if raw.then > VERIFY_READINGS_MAX {
        return Err(format!("verify.then is {VERIFY_READINGS_MAX} at most"));
    }
    let every = match (&raw.every, raw.then) {
        (Some(every), _) => duration("every", every)?,
        (None, 0) => 0,
        (None, _) => return Err("verify.then needs every: how far apart the readings are".into()),
    };
    Ok(Verify {
        probe: raw.probe,
        of: raw.of,
        first_after,
        then: raw.then,
        every,
    })
}

#[cfg(test)]
mod tests;
