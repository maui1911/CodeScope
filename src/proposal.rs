//! A proposal on an ask, as CodeScope shows it (`docs/bots/host-api.md` §5): the action with
//! its exact command, or the whole message a `mail.send` sends or text a ticket gets, where it
//! runs, the check the host ran first, and where it stands. The host sends it as JSON on the
//! ask; this reads it once, clipped but for a message's text, so drawing it is plain.

use std::sync::Arc;

use codescope_bots_proto::hides;
use serde_json::{Map, Value};

use crate::bot_connect::{self, ConnectView};
use crate::bot_list::ListView;
use crate::bot_mailbox::{self, MailboxView};
use crate::bot_proposed::{self, ProposedView};
use crate::bot_self::{self, SelfView};
use crate::bots::clip;

const LABEL_MAX: usize = 80;
const COMMAND_MAX: usize = 600;
/// The lines of a check's output an ask shows.
const CHECK_LINES: usize = 60;
const CHECK_MAX: usize = 6_000;
/// The characters of a commit an ask shows.
const COMMIT_SHOWN: usize = 12;
const ADDRESS_MAX: usize = 320;
const SUBJECT_MAX: usize = 998;

/// Where a proposal stands, as the host says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Standing {
    /// The host still pins and checks it; nobody can approve it yet.
    Checking,
    /// Its check failed; nobody can approve it.
    CheckFailed,
    /// Choosing its option approves it.
    Open,
    /// Settled: `approved`, `expired`, `closed` or `revised`.
    Settled(String),
}

/// What an `irreversible`, `outward`, `change` or `read` action does to the world.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Effect {
    Read,
    Change,
    Outward,
    Irreversible,
}

impl Effect {
    fn parse(text: &str) -> Effect {
        match text {
            "read" => Effect::Read,
            "change" => Effect::Change,
            "outward" => Effect::Outward,
            // Unknown words read as the most dangerous, so the PIN guards them too.
            _ => Effect::Irreversible,
        }
    }
}

/// The message a `mail.send` proposal sends, as its ask shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MailView {
    pub from: String,
    pub to: String,
    pub subject: String,
    /// The reply's text, whole: choosing the option approves exactly it.
    pub text: String,
    pub message_id: String,
}

impl MailView {
    fn read(data: &Value) -> Option<MailView> {
        let to = data.get("to").and_then(Value::as_str).filter(|to| !to.is_empty())?;
        let body = data.get("text").and_then(Value::as_str)?;
        Some(MailView {
            from: clip(text(data, "from"), ADDRESS_MAX),
            to: clip(to, ADDRESS_MAX),
            subject: clip(text(data, "subject"), SUBJECT_MAX),
            text: body.to_string(),
            message_id: clip(text(data, "message_id"), ADDRESS_MAX),
        })
    }
}

/// What a `ticket.note` or `ticket.reply` proposal posts, as its ask shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TicketView {
    /// The conversation: `#1017 · its subject`.
    pub on: String,
    /// The customer a reply goes to.
    pub to: Option<String>,
    /// The addresses a reply goes to as copies.
    pub cc: Vec<String>,
    /// The addresses a reply goes to as blind copies.
    pub bcc: Vec<String>,
    /// A reply, which FreeScout mails; otherwise an internal note.
    pub reply: bool,
    /// The text, whole: choosing the option approves exactly it.
    pub text: String,
}

impl TicketView {
    fn read(data: &Value) -> Option<TicketView> {
        let body = data.get("text").and_then(Value::as_str).filter(|text| !text.is_empty())?;
        let named = match data.get("number").and_then(Value::as_u64) {
            Some(number) => format!("#{number}"),
            None => {
                let conversation = data.get("conversation").and_then(Value::as_u64)?;
                format!("{} {conversation}", text(data, "connector"))
            }
        };
        let on = match text(data, "subject") {
            "" => named,
            subject => format!("{named} · {subject}"),
        };
        let reply = match text(data, "kind") {
            "reply" => true,
            "note" => false,
            _ => return None,
        };
        let to = data.get("to").and_then(Value::as_str).filter(|to| !to.is_empty());
        let addresses = |key: &str| -> Vec<String> {
            let listed = data.get(key).and_then(Value::as_array).map(Vec::as_slice);
            let listed = listed.unwrap_or_default().iter().filter_map(Value::as_str);
            listed.take(ADDRESSES_SHOWN).map(|to| clip(to, ADDRESS_MAX)).collect()
        };
        Some(TicketView {
            on: clip(&on, SUBJECT_MAX),
            to: to.map(|to| clip(to, ADDRESS_MAX)),
            cc: addresses("cc"),
            bcc: addresses("bcc"),
            reply,
            text: body.to_string(),
        })
    }

    /// Where it goes, as its ask says it: a reply's addresses, or that a note stays inside.
    pub fn goes(&self) -> String {
        if !self.reply {
            return "An internal note: the customer never sees it.".to_string();
        }
        let to = self.to.as_deref().unwrap_or("the customer");
        let copies = |label: &str, to: &[String]| {
            (!to.is_empty()).then(|| format!("{label} {}", to.join(", ")))
        };
        let copies: Vec<String> =
            [copies("cc", &self.cc), copies("bcc", &self.bcc)].into_iter().flatten().collect();
        match copies.as_slice() {
            [] => format!("A reply: FreeScout mails it to {to}."),
            copies => format!("A reply: FreeScout mails it to {to}, {}.", copies.join(" and ")),
        }
    }
}

/// What a `board.file` proposal files, as its ask shows it: the repository, the issue's title
/// and its whole text. The host adds a line that names the bot, its case and its host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct IssueView {
    pub repo: String,
    pub title: String,
    /// The text, whole: choosing the option approves exactly it.
    pub text: String,
}

impl IssueView {
    fn read(input: &Value) -> Option<IssueView> {
        let field = |key: &str| {
            input.get(key).and_then(Value::as_str).filter(|value| !value.is_empty())
        };
        // Each whole, clipped by nothing: the hash covers all of it, and the host bounds them.
        Some(IssueView {
            repo: field("repo")?.to_string(),
            title: field("title")?.to_string(),
            text: field("text")?.to_string(),
        })
    }
}

/// The most of a request's body a card draws; the host's own limits stay below it.
const BODY_MAX: usize = 400_000;

/// What a connection's change sends, as its ask shows it: the whole request but for the key,
/// which the host adds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RequestView {
    /// What the owner calls the service.
    pub service: String,
    /// The method and the address: `POST https://api.books.example/v1/bookings`.
    pub line: String,
    /// The headers that go along because the connection has them, each `name: value`.
    pub headers: Vec<String>,
    /// The body, a field on each line; none for a request without one.
    pub body: Option<String>,
    /// The body goes as a form instead of JSON.
    pub form: bool,
}

impl RequestView {
    /// `None` when it holds what this does not know, or text that hides or turns around: the
    /// card could show something else than what goes out.
    pub fn read(data: &Value) -> Option<RequestView> {
        let fields = data.as_object()?;
        let known = ["title", "method", "url", "headers", "body", "form"];
        let field = |key: &str| {
            fields.get(key).and_then(Value::as_str).filter(|value| !value.is_empty())
        };
        let form = match fields.get("form") {
            None => false,
            Some(form) => form.as_bool()?,
        };
        let body = match fields.get("body") {
            None => None,
            Some(body) => Some(serde_json::to_string_pretty(body).ok()?),
        };
        let headers = match fields.get("headers") {
            None => Vec::new(),
            Some(headers) => headers
                .as_object()?
                .iter()
                .map(|(name, value)| Some(format!("{name}: {}", value.as_str()?)))
                .collect::<Option<Vec<_>>>()?,
        };
        let view = RequestView {
            headers,
            service: field("title")?.to_string(),
            line: format!("{} {}", field("method")?, field("url")?),
            body,
            form,
        };
        let plain = |text: &str| !text.chars().any(hides);
        let whole = view.body.as_deref().is_none_or(|body| body.len() <= BODY_MAX && plain(body));
        let all = fields.keys().all(|key| known.contains(&key.as_str()));
        let clear =
            view.headers.iter().chain([&view.service, &view.line]).all(|text| plain(text));
        (all && whole && clear).then_some(view)
    }
}

const ADDRESSES_SHOWN: usize = 20;

const PROPOSAL_KEYS: [&str; 18] = [
    "id",
    "hash",
    "status",
    "option",
    "action",
    "effect",
    "input",
    "argv",
    "commits",
    "valid_until",
    "host",
    "repo",
    "check",
    "check_first",
    "mail",
    "ticket",
    "request",
    "items",
];

/// A proposal, read for drawing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProposalView {
    /// `p_2`.
    pub id: String,
    /// The option it rides on.
    pub option: String,
    pub action: String,
    pub effect: Effect,
    /// The command, as the runner gets it.
    pub command: String,
    /// `on web-1`, or `from infra @ 1a2b3c4d5e6f` for a playbook.
    pub target: Option<String>,
    /// What approving it sends: the hash shown.
    pub hash: String,
    pub standing: Standing,
    /// Until when it can be approved, RFC 3339.
    pub valid_until: Option<String>,
    /// The check's output, its diff, when it ran one.
    pub check: Option<String>,
    /// The check said more than is shown.
    pub check_cut: bool,
    /// Its input, which *Edit* changes.
    pub input: Map<String, Value>,
    /// The message it sends, for a `mail.send`.
    pub mail: Option<MailView>,
    /// What it posts on a FreeScout conversation, for a `ticket.note` or `ticket.reply`.
    pub ticket: Option<TicketView>,
    /// The issue it files, for a `board.file`.
    pub issue: Option<IssueView>,
    /// What it sends to a connected service.
    pub request: Option<RequestView>,
    /// The requests of a list, which the owner ticks.
    pub list: Option<Arc<ListView>>,
    /// Who a bot proposes to be, for a `~self`.
    pub itself: Option<Arc<SelfView>>,
    /// The service it connects, for a `~connect`.
    pub connects: Option<Arc<ConnectView>>,
    /// The mailbox it connects, for a `~mailbox`.
    pub mailbox: Option<Arc<MailboxView>>,
    /// The bot it makes, for a `~bot`.
    pub proposed: Option<Arc<ProposedView>>,
    /// It sends a message or posts a text CodeScope cannot read, holds what CodeScope does not
    /// know, or shows nothing of what it does, so CodeScope does not approve it.
    pub unreadable: bool,
}

fn text<'a>(data: &'a Value, key: &str) -> &'a str {
    data.get(key).and_then(Value::as_str).unwrap_or_default()
}

impl ProposalView {
    /// Reads the `proposal` of an ask; `None` for one without an id or hash.
    pub fn read(data: &Value) -> Option<ProposalView> {
        let (id, hash) = (text(data, "id"), text(data, "hash"));
        if id.is_empty() {
            return None;
        }
        let standing = match text(data, "status") {
            "checking" => Standing::Checking,
            "check_failed" => Standing::CheckFailed,
            "open" => Standing::Open,
            other => Standing::Settled(other.to_string()),
        };
        let argv: Vec<&str> = data
            .get("argv")
            .and_then(Value::as_array)
            .map(|argv| argv.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        let target = match data.pointer("/repo/name").and_then(Value::as_str) {
            Some(repo) => {
                let commit = data.pointer(&format!("/commits/{repo}")).and_then(Value::as_str);
                Some(match commit {
                    Some(commit) => {
                        let short: String = commit.chars().take(COMMIT_SHOWN).collect();
                        format!("from {repo} @ {short}")
                    }
                    None => format!("from {repo}, its commit not pinned yet"),
                })
            }
            None => data.get("host").and_then(Value::as_str).map(|host| format!("on {host}")),
        };
        let output = data.pointer("/check/output").and_then(Value::as_str);
        let check = output.map(|output| {
            let shown = output.lines().take(CHECK_LINES).collect::<Vec<_>>().join("\n");
            clip(&shown, CHECK_MAX)
        });
        let mail = data.get("mail").and_then(MailView::read);
        let sends = data.get("mail").is_some() || text(data, "action") == "mail.send";
        let ticket = data.get("ticket").and_then(TicketView::read);
        let posts = data.get("ticket").is_some();
        // The host's own board.file runs no command; an action of the owner's that carries the
        // name on a host without a board does, and its card shows the command.
        let files = text(data, "action") == "board.file"
            && argv.is_empty()
            && data.get("request").is_none();
        let issue = data.get("input").filter(|_| files).and_then(IssueView::read);
        let request = data.get("request").and_then(RequestView::read);
        let lists = data.get("items").is_some();
        // It has no other thing to carry out, which this would not show.
        let alone = ["input", "argv", "request", "mail", "ticket", "host", "repo", "check"];
        let alone = alone.iter().all(|key| data.get(key).is_none());
        let list = data.get("items").filter(|_| alone).and_then(ListView::read).map(Arc::new);
        let becomes = text(data, "action") == bot_self::ACTION;
        let itself = SelfView::read(data).filter(|_| becomes).map(Arc::new);
        let is_form = text(data, "action") == bot_connect::ACTION;
        let connects = ConnectView::read(data).filter(|_| is_form).map(Arc::new);
        let is_mailbox = text(data, "action") == bot_mailbox::ACTION;
        let mailbox = MailboxView::read(data).filter(|_| is_mailbox).map(Arc::new);
        let is_bot = text(data, "action") == bot_proposed::ACTION;
        let proposed = ProposedView::read(data).filter(|_| is_bot).map(Arc::new);
        let check_cut = output.is_some_and(|output| {
            data.pointer("/check/clipped").and_then(Value::as_bool) == Some(true)
                || output.lines().count() > CHECK_LINES
                || output.chars().count() > CHECK_MAX
        });
        Some(ProposalView {
            id: clip(id, LABEL_MAX),
            option: clip(text(data, "option"), LABEL_MAX),
            action: clip(text(data, "action"), LABEL_MAX),
            effect: Effect::parse(text(data, "effect")),
            command: clip(&command_line(&argv), COMMAND_MAX),
            target: target.map(|target| clip(&target, LABEL_MAX)),
            hash: hash.to_string(),
            standing,
            valid_until: data.get("valid_until").and_then(Value::as_str).map(str::to_string),
            check,
            check_cut,
            input: data.get("input").and_then(Value::as_object).cloned().unwrap_or_default(),
            unreadable: if becomes {
                itself.is_none()
            } else if is_form {
                connects.is_none()
            } else if is_mailbox {
                mailbox.is_none()
            } else if is_bot {
                proposed.is_none()
            } else {
                (sends && mail.is_none())
                    || (posts && ticket.is_none())
                    || (files && issue.is_none())
                    || (lists && list.is_none())
                    || (data.get("request").is_some() && (request.is_none() || !argv.is_empty()))
                    || (argv.is_empty()
                        && mail.is_none()
                        && ticket.is_none()
                        && issue.is_none()
                        && request.is_none()
                        && list.is_none())
                    || data.as_object().is_some_and(|keys| {
                        keys.keys().any(|key| !PROPOSAL_KEYS.contains(&key.as_str()))
                    })
            },
            itself,
            connects,
            mailbox,
            proposed,
            mail,
            ticket,
            issue,
            request,
            list,
        })
    }

    /// Whether choosing its option now approves it.
    pub fn approvable(&self) -> bool {
        self.standing == Standing::Open && !self.hash.is_empty() && !self.unreadable
    }

    /// Whether its ask shows the command: it neither sends a message or a request nor posts a
    /// text.
    pub fn command_shown(&self) -> bool {
        let none = self.mail.is_none() && self.ticket.is_none() && self.issue.is_none();
        let form = self.itself.is_some()
            || self.connects.is_some()
            || self.mailbox.is_some()
            || self.proposed.is_some();
        let asks = self.request.is_some() || self.list.is_some();
        none && !asks && !form && !self.unreadable
    }

    /// Whether the owner can still edit it.
    pub fn editable(&self) -> bool {
        self.edit().is_some()
    }

    /// What the owner edits of it while it is not settled: the draft a send sends, the text a
    /// ticket action posts, or a command's input, field by field, when no value has a line
    /// break, which a one-line field cannot hold. None for one it cannot read whole.
    pub fn edit(&self) -> Option<Edit> {
        let open =
            matches!(self.standing, Standing::Open | Standing::Checking | Standing::CheckFailed);
        if !open || self.unreadable {
            return None;
        }
        if let Some(mail) = &self.mail {
            return Some(Edit::Draft(mail.text.clone()));
        }
        if self.ticket.is_some() || self.issue.is_some() {
            let text = self.input.get("text").and_then(Value::as_str)?;
            return Some(Edit::Text(text.to_string()));
        }
        let one_line =
            |value: &Value| value.as_str().is_none_or(|text| !text.contains(['\n', '\r']));
        (!self.input.is_empty() && self.input.values().all(one_line))
            .then(|| Edit::Fields(input_fields(&self.input)))
    }
}

/// What the owner edits of a proposal, and so how the host takes the edit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Edit {
    /// A command's input, field by field.
    Fields(Vec<InputField>),
    /// The draft a `mail.send` sends, whole: the host keeps the edit as the case's next draft.
    Draft(String),
    /// The text a ticket action posts, whole: its input `text`.
    Text(String),
}

/// `argv` as one line that keeps each argument whole: an argument with a space, a quote or a
/// sign a shell reads, or an empty one, is shown in single quotes, so `production database`
/// does not read as two.
pub(crate) fn command_line(argv: &[&str]) -> String {
    argv.iter()
        .map(|arg| {
            let plain = !arg.is_empty()
                && arg.chars().all(|c| c.is_alphanumeric() || "-_./:=@,+%".contains(c));
            if plain { (*arg).to_string() } else { format!("'{}'", arg.replace('\'', r"'\''")) }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// One field of an input being edited: its key, its text, and the JSON kind it was.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct InputField {
    pub key: String,
    pub text: String,
    kind: Kind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Text,
    Number,
    Bool,
    /// An array, an object or null, edited as JSON.
    Json,
}

/// An input's fields, in the order the host gave them, as text to edit.
pub(crate) fn input_fields(input: &Map<String, Value>) -> Vec<InputField> {
    input
        .iter()
        .map(|(key, value)| {
            let (text, kind) = match value {
                Value::String(text) => (text.clone(), Kind::Text),
                Value::Number(number) => (number.to_string(), Kind::Number),
                Value::Bool(flag) => (flag.to_string(), Kind::Bool),
                other => (other.to_string(), Kind::Json),
            };
            InputField { key: key.clone(), text, kind }
        })
        .collect()
}

/// The input the fields say, each as the kind it was; why not, for a field that does not read
/// as its kind.
pub(crate) fn input_from(fields: &[InputField]) -> Result<Value, String> {
    let mut input = Map::new();
    for field in fields {
        let typed = field.text.trim();
        let value = match field.kind {
            Kind::Text => Value::String(field.text.clone()),
            Kind::Number => serde_json::from_str::<serde_json::Number>(typed)
                .map(Value::Number)
                .map_err(|_| format!("{} is a number.", field.key))?,
            Kind::Bool => match typed {
                "true" => Value::Bool(true),
                "false" => Value::Bool(false),
                _ => return Err(format!("{} is true or false.", field.key)),
            },
            Kind::Json => serde_json::from_str(typed)
                .map_err(|err| format!("{} does not read as JSON: {err}", field.key))?,
        };
        input.insert(field.key.clone(), value);
    }
    Ok(Value::Object(input))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_command_proposal_reads_its_command_target_and_standing() {
        let read = ProposalView::read(&json!({
            "option": "A", "action": "docker.restart", "effect": "change",
            "input": { "host": "web-1", "container": "api" },
            "host": "web-1", "argv": ["docker", "restart", "api"],
            "commits": { "bots": "abc" }, "valid_until": "2026-12-12T05:00:00Z",
            "id": "p_2", "hash": "sha256:ab", "status": "open" }))
        .unwrap();
        assert_eq!(read.command, "docker restart api");
        assert_eq!(read.target.as_deref(), Some("on web-1"));
        assert_eq!(read.effect, Effect::Change);
        assert!(read.approvable() && read.editable());
        assert_eq!(read.check, None);
    }

    #[test]
    fn a_command_keeps_each_argument_whole() {
        assert_eq!(command_line(&["dropdb", "old"]), "dropdb old");
        assert_eq!(
            command_line(&["dropdb", "production database", "", "it's"]),
            r"dropdb 'production database' '' 'it'\''s'"
        );
        assert_eq!(command_line(&["echo", "$HOME;rm"]), "echo '$HOME;rm'");
    }

    #[test]
    fn a_request_to_a_service_is_shown_whole_and_one_that_hides_something_is_not_approved() {
        let data = json!({
            "option": "A", "action": "books.draft-booking", "effect": "change", "argv": [],
            "input": { "supplier": "s-7", "amount": "121.50" },
            "request": { "title": "Example Books", "method": "POST",
                         "url": "https://api.books.example/v1/bookings",
                         "headers": { "X-Tenant": "main" }, "body": { "amount": 121.5 } },
            "commits": { "bots": "abc" }, "id": "p_3", "hash": "sha256:ab", "status": "open" });
        let read = ProposalView::read(&data).unwrap();
        let request = read.request.as_ref().unwrap();
        assert_eq!(request.line, "POST https://api.books.example/v1/bookings");
        assert_eq!(request.headers, ["X-Tenant: main"]);
        assert_eq!(request.body.as_deref(), Some("{\n  \"amount\": 121.5\n}"));
        assert!(read.approvable() && !read.command_shown() && !request.form, "{read:?}");
        assert!(matches!(read.edit(), Some(Edit::Fields(fields)) if fields.len() == 2));
        let refused = |change: &dyn Fn(&mut Value)| {
            let mut data = data.clone();
            change(&mut data);
            let read = ProposalView::read(&data).unwrap();
            assert!(read.unreadable && !read.approvable() && !read.command_shown(), "{data}");
        };
        refused(&|data| data["request"] = json!(null));
        refused(&|data| data["request"]["url"] = json!(""));
        refused(&|data| data["request"]["also"] = json!(1));
        refused(&|data| data["request"]["form"] = json!("yes"));
        refused(&|data| data["request"]["headers"] = json!({ "X-Tenant": 1 }));
        refused(&|data| data["request"]["headers"] = json!(["X-Tenant"]));
        refused(&|data| data["request"]["title"] = json!("a\u{200b}b"));
        refused(&|data| data["request"]["body"]["note"] = json!("b\u{202e}c"));
        refused(&|data| data["request"]["body"]["note"] = json!("x".repeat(BODY_MAX)));
        refused(&|data| data["argv"] = json!(["ls"]));
    }

    #[test]
    fn a_playbook_proposal_shows_its_pinned_commit_and_its_check() {
        let mut data = json!({
            "option": "A", "action": "ansible.site", "effect": "irreversible",
            "argv": ["ansible-playbook", "site.yml"],
            "repo": { "name": "infra", "url": "git@x:infra", "branch": "main" },
            "commits": { "bots": "abc" }, "id": "p_3", "hash": "", "status": "checking" });
        let checking = ProposalView::read(&data).unwrap();
        assert_eq!(checking.target.as_deref(), Some("from infra, its commit not pinned yet"));
        assert_eq!(checking.standing, Standing::Checking);
        assert!(!checking.approvable(), "a proposal still checked is not approved");

        data["commits"]["infra"] = json!("0123456789abcdef0123");
        data["status"] = json!("open");
        data["hash"] = json!("sha256:cd");
        let lines: Vec<String> = (0..100).map(|n| format!("line {n}")).collect();
        data["check"] = json!({ "output": lines.join("\n"), "clipped": false, "digest": "d" });
        let checked = ProposalView::read(&data).unwrap();
        assert_eq!(checked.target.as_deref(), Some("from infra @ 0123456789ab"));
        assert_eq!(checked.check.as_deref().unwrap().lines().count(), CHECK_LINES);
        assert!(checked.check_cut);
        assert_eq!(checked.effect, Effect::Irreversible);
    }

    #[test]
    fn a_send_shows_its_whole_message_and_one_it_cannot_read_is_not_approved() {
        let text = format!("Dear Ann,\n\n{}\n", "A corrected invoice follows. ".repeat(400));
        let mut data = json!({
            "option": "A", "action": "mail.send", "effect": "outward", "input": {}, "argv": [],
            "mail": { "connector": "support", "from": "support@example.com",
                      "to": "ann@customer.example", "subject": "Re: Invoice 2026-118",
                      "draft": 2, "message_id": "cs-reply-c1-v2@example.com", "text": text,
                      "message": "From: support@example.com\r\n…" },
            "id": "p_5", "hash": "sha256:ef", "status": "open" });
        let read = ProposalView::read(&data).unwrap();
        let mail = read.mail.as_ref().unwrap();
        assert_eq!(mail.to, "ann@customer.example");
        assert_eq!(mail.from, "support@example.com");
        assert_eq!(mail.subject, "Re: Invoice 2026-118");
        assert_eq!(mail.text, text, "the text is whole, however long");
        assert_eq!(mail.message_id, "cs-reply-c1-v2@example.com");
        assert!(read.approvable(), "{read:?}");
        assert_eq!(read.edit(), Some(Edit::Draft(text.clone())), "its draft is edited, whole");

        data["mail"] = json!({ "to": "ann@customer.example" });
        let unreadable = ProposalView::read(&data).unwrap();
        assert!(unreadable.unreadable && !unreadable.approvable());
        assert!(!unreadable.editable(), "a message it cannot read is no draft to edit");
        data.as_object_mut().unwrap().remove("mail");
        assert!(!ProposalView::read(&data).unwrap().approvable(), "a send without its message");
    }

    #[test]
    fn a_board_file_shows_the_issue_it_files_and_its_text_is_edited() {
        // Phase 2's run: Concierge proposed filing a bug, and CodeScope could not read it.
        let text = "What happens: Download PDF returns a 500.\n\nExpected: the PDF downloads.";
        let mut data = json!({
            "option": "A", "action": "board.file", "effect": "change", "argv": [],
            "input": { "repo": "git/acme/portal", "title": "Download PDF returns 500",
                       "text": text },
            "commits": { "bots": "5c1c9cd6" },
            "id": "p_3", "hash": "sha256:1b", "status": "open" });
        let read = ProposalView::read(&data).unwrap();
        let issue = read.issue.as_ref().unwrap();
        assert_eq!(issue.repo, "git/acme/portal");
        assert_eq!(issue.title, "Download PDF returns 500");
        assert_eq!(issue.text, text, "the text is whole");
        assert!(read.approvable(), "{read:?}");
        assert!(!read.command_shown(), "it runs no command");
        assert_eq!(read.edit(), Some(Edit::Text(text.into())), "its text is edited, whole");
        let long = format!("git/acme/{}", "portal-".repeat(20));
        data["input"]["repo"] = json!(long);
        let issue = ProposalView::read(&data).unwrap().issue.unwrap();
        assert_eq!(issue.repo, long, "the repo it goes in, whole");
        // An action of the owner's own actions.json may carry the name on a host with no board:
        // it runs a command, and the card shows the command.
        data["argv"] = json!(["file-issue", "git/acme/portal"]);
        let command = ProposalView::read(&data).unwrap();
        assert!(command.issue.is_none() && command.command_shown(), "{command:?}");
        data["argv"] = json!([]);
        data["input"]["title"] = Value::Null;
        assert!(ProposalView::read(&data).unwrap().unreadable, "an issue without its title");
    }

    #[test]
    fn a_ticket_post_shows_its_conversation_and_whole_text_and_one_unread_is_not_approved() {
        let text = format!("Dear Ann,\n\n{}", "The corrected invoice is attached. ".repeat(300));
        let mut data = json!({
            "option": "A", "action": "ticket.reply", "effect": "outward",
            "input": { "text": text }, "argv": [],
            "ticket": { "connector": "freescout", "conversation": 481, "number": 1017,
                        "subject": "Invoice 2026-118 shows last month's hours",
                        "to": "ann@customer.example", "kind": "reply", "text": text },
            "id": "p_6", "hash": "sha256:01", "status": "open" });
        let read = ProposalView::read(&data).unwrap();
        let ticket = read.ticket.as_ref().unwrap();
        assert_eq!(ticket.on, "#1017 · Invoice 2026-118 shows last month's hours");
        assert_eq!(ticket.to.as_deref(), Some("ann@customer.example"));
        assert!(ticket.reply);
        assert_eq!(ticket.text, text, "the text is whole, however long");
        assert!(read.approvable(), "{read:?}");
        assert_eq!(read.edit(), Some(Edit::Text(text.clone())), "its text is edited, whole");
        assert_eq!(ticket.goes(), "A reply: FreeScout mails it to ann@customer.example.");
        data["ticket"]["cc"] = json!(["carol@customer.example", "dan@customer.example"]);
        data["ticket"]["bcc"] = json!(["files@example.com"]);
        let copied = ProposalView::read(&data).unwrap().ticket.unwrap();
        let goes = "A reply: FreeScout mails it to ann@customer.example, cc \
                    carol@customer.example, dan@customer.example and bcc files@example.com.";
        assert_eq!(copied.goes(), goes);
        data["ticket"]["kind"] = json!("forward");
        assert!(ProposalView::read(&data).unwrap().unreadable, "a kind it does not know");
        data["input"] = json!({ "text": "One line." });
        data["ticket"]["kind"] = json!("reply");
        let one = ProposalView::read(&data).unwrap().edit();
        assert_eq!(one, Some(Edit::Text("One line.".into())), "one line is a text too");

        data["ticket"]["kind"] = json!("note");
        data["ticket"]["to"] = Value::Null;
        data["ticket"]["number"] = Value::Null;
        data["ticket"]["subject"] = Value::Null;
        let note = ProposalView::read(&data).unwrap();
        let ticket = note.ticket.unwrap();
        assert_eq!(ticket.goes(), "An internal note: the customer never sees it.");
        assert_eq!((ticket.on.as_str(), ticket.to, ticket.reply), ("freescout 481", None, false));

        data["ticket"] = json!({ "kind": "reply", "conversation": 481 });
        let unreadable = ProposalView::read(&data).unwrap();
        assert!(unreadable.unreadable && !unreadable.approvable(), "a post without its text");
    }

    #[test]
    fn a_proposal_that_shows_nothing_of_what_it_does_or_holds_more_is_not_approved() {
        let mut data = json!({
            "option": "A", "action": "sms.send", "effect": "outward",
            "input": { "to": "+31600000000" }, "argv": [],
            "id": "p_7", "hash": "sha256:02", "status": "open" });
        let bare = ProposalView::read(&data).unwrap();
        assert!(bare.unreadable && !bare.approvable(), "no command, no block it knows");
        data["argv"] = json!(["notify", "owner"]);
        assert!(ProposalView::read(&data).unwrap().approvable(), "{data}");
        data["sms"] = json!({ "to": "+31600000000", "text": "Down." });
        let more = ProposalView::read(&data).unwrap();
        assert!(more.unreadable && !more.approvable(), "a block CodeScope does not know");
    }

    #[test]
    fn a_settled_or_unknown_proposal_is_neither_approved_nor_edited() {
        let revised = json!({ "id": "p_1", "hash": "sha256:ab", "status": "revised",
            "effect": "made-up" });
        let read = ProposalView::read(&revised).unwrap();
        assert_eq!(read.standing, Standing::Settled("revised".into()));
        assert!(!read.approvable() && !read.editable());
        assert_eq!(read.effect, Effect::Irreversible, "an unknown effect asks for the PIN");
        assert_eq!(ProposalView::read(&json!({ "hash": "x" })), None);
    }

    #[test]
    fn an_edit_keeps_each_fields_kind_and_names_one_that_does_not_read() {
        let input = json!({ "container": "api", "lines": 50, "follow": false, "tags": ["a"] });
        let mut fields = input_fields(input.as_object().unwrap());
        let keys: Vec<&str> = fields.iter().map(|f| f.key.as_str()).collect();
        assert_eq!(keys, ["container", "lines", "follow", "tags"]);
        assert_eq!(input_from(&fields).unwrap(), input);

        fields[0].text = "web".into();
        fields[1].text = " 200 ".into();
        assert_eq!(
            input_from(&fields).unwrap(),
            json!({ "container": "web", "lines": 200, "follow": false, "tags": ["a"] })
        );
        fields[1].text = "many".into();
        assert_eq!(input_from(&fields).unwrap_err(), "lines is a number.");
        fields[1].text = "1".into();
        fields[2].text = "yes".into();
        assert_eq!(input_from(&fields).unwrap_err(), "follow is true or false.");
    }
}
