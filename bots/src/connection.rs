//! A connection: a service with an HTTP API, as data in `connectors.json`. It holds one address,
//! a way to sign in, and the requests that may be made; what is not on that list cannot be done.
//! A request that reads is a bot's to make with `look_up`, one that changes is an action. The
//! host makes both and adds the key, which no bot sees. See `docs/bots/connectors.md` §14.

use std::collections::{BTreeMap, BTreeSet};

use codescope_bots_proto::hides;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::actions::{self, Action, Effect, Input, Policy, Runner};
use crate::connectors::{Connector, SecretRef};

pub mod call;
pub mod keys;
pub mod looking;
pub mod mailbox;
pub mod page;
pub mod servers;
pub mod working;

/// Whether `action` is that of a form that connects something: its approval brings a key.
pub fn is_form(action: &Value) -> bool {
    *action == working::ACTION || *action == mailbox::ACTION
}

const TITLE_MAX: usize = 60;
const WHAT_MAX: usize = 200;
const REQUESTS_MAX: usize = 60;
/// With the connector's name and a dot before it, a request's name makes an action's id.
const NAME_MAX: usize = 31;
const WORD_MAX: usize = 32;
/// The most words of a `one_of` that was worked out: a bot's instructions list them.
const WORDS_MAX: usize = 12;
/// The headers the host sets by itself, which a connection may not.
const OWN_HEADERS: [&str; 10] = [
    "authorization",
    "connection",
    "content-length",
    "content-type",
    "cookie",
    "expect",
    "host",
    "proxy-authorization",
    "transfer-encoding",
    "upgrade",
];

/// A service with an HTTP API, as `connectors.json` describes it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Connection {
    /// What the owner calls the service.
    pub title: String,
    /// Where its API answers; every request goes under it, and the key nowhere else.
    pub url: String,
    /// How the host signs in; none for an API that asks for nothing.
    #[serde(default)]
    pub sign_in: Option<SignIn>,
    /// Headers that go with every request, such as a version the API asks for.
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    /// The requests that may be made, by name.
    pub requests: BTreeMap<String, Request>,
    /// Whether a wake worked it out from pages of the web: a bot then reads none of its words,
    /// only the names of its requests and their inputs.
    #[serde(default)]
    pub worked_out: bool,
}

/// How the host signs in: where it puts the key.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase", deny_unknown_fields)]
pub enum SignIn {
    /// `Authorization: Bearer <key>`.
    Bearer {
        /// The key.
        key: SecretRef,
    },
    /// A header of its own, such as `X-Api-Key: <key>`.
    Header {
        /// The header.
        name: String,
        /// What goes before the key in it, such as `Token `.
        #[serde(default)]
        prefix: String,
        /// The key.
        key: SecretRef,
    },
    /// HTTP basic auth.
    Basic {
        /// The user, whose password the key is; without one, the key is `user:password` whole.
        #[serde(default)]
        user: Option<String>,
        /// The key.
        key: SecretRef,
    },
    /// A parameter of the address, such as `?api_key=<key>`.
    Query {
        /// The parameter.
        name: String,
        /// The key.
        key: SecretRef,
    },
}

impl SignIn {
    /// The key, by its name in the secret store.
    pub fn key(&self) -> &SecretRef {
        match self {
            SignIn::Bearer { key }
            | SignIn::Header { key, .. }
            | SignIn::Basic { key, .. }
            | SignIn::Query { key, .. } => key,
        }
    }
}

/// The methods a request takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "UPPERCASE")]
#[allow(missing_docs)]
pub enum Method {
    Get,
    Post,
    Put,
    Patch,
    Delete,
}

/// One request a connection may make. `{name}` in its path, its query or its body is the input
/// of that name; a brace itself is written twice.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    /// One line on what it does, for the owner and the bot.
    pub what: String,
    /// Its method; a request that reads is a `GET`.
    pub method: Method,
    /// Its path under the connection's address, `/suppliers/{supplier}`.
    pub path: String,
    /// The parameters after the path; one whose optional input is left out goes with it.
    #[serde(default)]
    pub query: BTreeMap<String, String>,
    /// Its body. Text that is exactly one `{name}` takes that input's own kind, such as a number.
    #[serde(default)]
    pub body: Option<Value>,
    /// Whether the body goes as a form instead of JSON.
    #[serde(default)]
    pub form: bool,
    /// What a bot fills in, by name.
    #[serde(default)]
    pub input: BTreeMap<String, Takes>,
    /// How far it reaches.
    pub effect: Effect,
    /// Whether it asks first, which it does by default.
    #[serde(default)]
    pub policy: Option<Policy>,
    /// Whether `auto` holds on a case with outside text too.
    #[serde(default)]
    pub auto_when_tainted: bool,
    /// The inputs that make a change the same one; the host makes the same one once.
    #[serde(default)]
    pub same: Vec<String>,
    /// Whether what it answers can hold text from outside; true unless the owner says not.
    #[serde(default = "yes")]
    pub outside: bool,
}

fn yes() -> bool {
    true
}

/// What an input takes, as `connectors.json` says it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(untagged, expecting = "an input is a type, {\"type\": ...} or {\"one_of\": [...]}")]
pub enum Takes {
    /// A type by its name.
    Named(Kind),
    /// A type, which may be left out.
    Typed(Typed),
    /// One of these words, which may be left out.
    OneOf(OneOf),
}

/// A type that may be left out.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Typed {
    #[serde(rename = "type")]
    kind: Kind,
    #[serde(default)]
    optional: bool,
}

/// Words to choose from.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OneOf {
    one_of: Vec<String>,
    #[serde(default)]
    optional: bool,
}

/// The types of an input.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// One line of text.
    Line,
    /// Text of several lines.
    Text,
    /// A number, `1234.56`.
    Number,
    /// A day, `2026-12-31`.
    Date,
    /// `yes` or `no`, which goes out as true or false.
    YesNo,
}

impl Takes {
    fn input(&self) -> Input {
        let of = |kind: Kind| match kind {
            Kind::Line => Input::Line,
            Kind::Text => Input::Text,
            Kind::Number => Input::Number,
            Kind::Date => Input::Date,
            Kind::YesNo => Input::YesNo,
        };
        let (input, optional) = match self {
            Takes::Named(kind) => (of(*kind), false),
            Takes::Typed(typed) => (of(typed.kind), typed.optional),
            Takes::OneOf(words) => (Input::OneOf(words.one_of.clone()), words.optional),
        };
        if optional { Input::Optional(Box::new(input)) } else { input }
    }
}

/// A request filled in: exactly what goes out but for the key, which the owner approves.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Filled {
    /// What the owner calls the service.
    pub title: String,
    /// The method.
    pub method: Method,
    /// The whole address, without a key that goes in it.
    pub url: String,
    /// The headers the connection has with every request; the host's own are not among them.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    /// The body.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<Value>,
    /// Whether the body goes as a form instead of JSON.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub form: bool,
}

#[derive(Debug, PartialEq, Eq)]
enum Piece {
    Text(String),
    Input(String),
}

fn pieces(text: &str) -> Result<Vec<Piece>, String> {
    let mut all = Vec::new();
    let mut plain = String::new();
    let mut rest = text;
    while let Some(c) = rest.chars().next() {
        rest = &rest[c.len_utf8()..];
        match c {
            '{' | '}' if rest.starts_with(c) => {
                rest = &rest[1..];
                plain.push(c);
            }
            '{' => {
                let Some((name, after)) = rest.split_once('}') else {
                    return Err(format!("{text:?} opens a brace it never closes"));
                };
                if !actions::is_input_name(name) {
                    return Err(format!("{text:?} holds {{{name}}}, which names no input"));
                }
                rest = after;
                if !plain.is_empty() {
                    all.push(Piece::Text(std::mem::take(&mut plain)));
                }
                all.push(Piece::Input(name.to_string()));
            }
            '}' => return Err(format!("{text:?} closes a brace it never opened")),
            other => plain.push(other),
        }
    }
    if !plain.is_empty() {
        all.push(Piece::Text(plain));
    }
    Ok(all)
}

type Values = BTreeMap<String, String>;

impl Request {
    /// Its inputs, as an action takes them.
    pub fn inputs(&self) -> BTreeMap<String, Input> {
        self.input.iter().map(|(name, takes)| (name.clone(), takes.input())).collect()
    }

    /// Whether it can be made without any input.
    pub fn needs_nothing(&self) -> bool {
        self.input.values().all(|takes| matches!(takes.input(), Input::Optional(_)))
    }

    /// What `text` becomes with `values`; `None` when an input in it was left out.
    fn said(&self, text: &str, values: &Values) -> Option<String> {
        let mut out = String::new();
        for piece in pieces(text).ok()? {
            match piece {
                Piece::Text(text) => out.push_str(&text),
                Piece::Input(name) => match self.typed(&name, values)? {
                    Value::Bool(yes) => out.push_str(if yes { "true" } else { "false" }),
                    _ => out.push_str(values.get(&name)?),
                },
            }
        }
        Some(out)
    }

    /// The value of input `name` as JSON: a number is a number, yes is true.
    fn typed(&self, name: &str, values: &Values) -> Option<Value> {
        let value = values.get(name)?;
        let input = self.input.get(name)?.input();
        let kind = if let Input::Optional(kind) = input { *kind } else { input };
        Some(match kind {
            Input::Number => serde_json::from_str(value).ok()?,
            Input::YesNo => Value::Bool(value == "yes"),
            _ => Value::from(value.as_str()),
        })
    }

    fn body(&self, template: &Value, values: &Values) -> Option<Value> {
        Some(match template {
            Value::String(text) => match pieces(text).ok()?.as_slice() {
                [Piece::Input(name)] => self.typed(name, values)?,
                _ => Value::from(self.said(text, values)?),
            },
            Value::Array(items) => {
                items.iter().filter_map(|item| self.body(item, values)).collect()
            }
            Value::Object(fields) => {
                let filled = fields.iter();
                let filled = filled.filter_map(|(k, v)| Some((k.clone(), self.body(v, values)?)));
                Value::Object(filled.collect::<Map<String, Value>>())
            }
            other => other.clone(),
        })
    }

    /// The request as it goes out to `connection` with `values`, which fit its inputs. `Err`
    /// says which value the address can't hold.
    pub fn fill(&self, connection: &Connection, values: &Values) -> Result<Filled, String> {
        let mut url = reqwest::Url::parse(&connection.url).map_err(|e| e.to_string())?;
        for part in self.path.split('/').skip(1) {
            let said = self.said(part, values).unwrap_or_default();
            // A server that takes %2F for a slash would leave the path the owner wrote.
            if matches!(said.trim(), "." | "..") || (part != said && said.contains(['/', '\\'])) {
                return Err(format!("{said:?} can't go in an address: it would change its path"));
            }
            if let Ok(mut parts) = url.path_segments_mut() {
                parts.pop_if_empty().push(&said);
            }
        }
        let query: Vec<(&String, String)> = self
            .query
            .iter()
            .filter_map(|(name, value)| Some((name, self.said(value, values)?)))
            .collect();
        if !query.is_empty() {
            url.query_pairs_mut().extend_pairs(query);
        }
        Ok(Filled {
            title: connection.title.clone(),
            method: self.method,
            url: url.to_string(),
            headers: connection.headers.clone(),
            body: match self.body.as_ref().and_then(|body| self.body(body, values)) {
                // A form holds only texts: what is shown is what goes out.
                Some(Value::Object(fields)) if self.form => {
                    let text = |value: Value| match value {
                        Value::String(text) => text,
                        other => other.to_string(),
                    };
                    Some(fields.into_iter().map(|(name, v)| (name, text(v))).collect())
                }
                body => body,
            },
            form: self.form,
        })
    }

    /// What makes this change the same as another with the same: its `same` inputs by name, each
    /// written one way. `None` when it has none.
    pub fn identity(&self, values: &Values) -> Option<String> {
        if self.same.is_empty() {
            return None;
        }
        let same = self.same.iter().map(|name| {
            let value = match self.typed(name, values) {
                Some(Value::String(text)) => text.trim().to_string(),
                // 1, 1.0 and 1.00 are one number, and so are 0 and -0.
                Some(Value::Number(number)) => {
                    (number.as_f64().unwrap_or_default() + 0.0).to_string()
                }
                other => other.unwrap_or_default().to_string(),
            };
            (name, value)
        });
        serde_json::to_string(&same.collect::<BTreeMap<_, _>>()).ok()
    }

    fn check(&self) -> Result<(), String> {
        let line = |text: &str, max: usize| {
            !text.trim().is_empty()
                && text.chars().count() <= max
                && !text.chars().any(|c| c.is_control() || hides(c))
        };
        if !line(&self.what, WHAT_MAX) {
            return Err(format!("what is one line on what it does, {WHAT_MAX} characters at most"));
        }
        let reads = self.effect == Effect::Read;
        if self.effect == Effect::Notify {
            return Err("effect is read, change, outward or irreversible".into());
        }
        if reads && (self.method != Method::Get || self.body.is_some()) {
            return Err("a request that reads is a GET without a body; any other changes".into());
        }
        if reads && (self.policy.is_some() || self.auto_when_tainted || !self.same.is_empty()) {
            return Err("policy, auto_when_tainted and same are for a request that changes".into());
        }
        if self.method == Method::Get && self.body.is_some() {
            return Err("a GET has no body".into());
        }
        if self.form && !self.body.as_ref().is_some_and(is_flat) {
            return Err("a form's body is an object whose fields are text, numbers or yes and no"
                .into());
        }
        if self.effect == Effect::Irreversible && self.policy == Some(Policy::Auto) {
            return Err("what can't be undone never goes by itself: its policy is no auto".into());
        }
        if self.auto_when_tainted && self.effect != Effect::Change {
            return Err("auto_when_tainted is for a request whose effect is change".into());
        }
        let inputs = self.inputs();
        for (name, input) in &inputs {
            if !actions::is_input_name(name) {
                return Err(format!(
                    "input {name:?}: a name takes lowercase letters, digits and '_', starting \
                     with a letter"
                ));
            }
            let words = match input {
                Input::OneOf(words) => Some(words),
                Input::Optional(of) => match &**of {
                    Input::OneOf(words) => Some(words),
                    _ => None,
                },
                _ => None,
            };
            let fits = |word: &String| line(word, 100) && !word.starts_with('-');
            if words.is_some_and(|all| all.is_empty() || !all.iter().all(fits)) {
                return Err(format!(
                    "input {name}: one_of names the words it takes, each a line that does not \
                     start with '-'"
                ));
            }
        }
        let mut used = BTreeSet::new();
        let mut uses = |text: &str, required: bool| -> Result<(), String> {
            for piece in pieces(text)? {
                let Piece::Input(name) = piece else { continue };
                let Some(input) = inputs.get(&name) else {
                    return Err(format!("{text:?} holds {{{name}}}, which is no input of it"));
                };
                let whole_line = !matches!(input, Input::Optional(_) | Input::Text);
                if required && !whole_line {
                    return Err(format!(
                        "input {name} is in the path, so it is one line and never left out"
                    ));
                }
                used.insert(name);
            }
            Ok(())
        };
        let parts: Vec<&str> = self.path.split('/').collect();
        let empty_inside = parts.len() > 2 && parts[1..parts.len() - 1].contains(&"");
        let plain = !self.path.contains(['?', '#', '\\', '%'])
            && !self.path.chars().any(|c| c.is_control() || c.is_whitespace() || hides(c));
        if !parts[0].is_empty() || parts.len() < 2 || empty_inside || !plain {
            return Err(format!(
                "path {:?} starts with '/' and holds no '?', '#', '%' or space: what comes after \
                 a '?' is query",
                self.path
            ));
        }
        if parts.iter().any(|part| matches!(*part, "." | "..")) {
            return Err(format!("path {:?} climbs", self.path));
        }
        uses(&self.path, true)?;
        for value in self.query.values() {
            uses(value, false)?;
        }
        if let Some(body) = &self.body {
            texts(body, &mut |text| uses(text, false))?;
            if !exact(body) {
                return Err("its body holds a number of more than 15 digits: write it as text, as \
                            many programs can't hold it"
                    .into());
            }
        }
        if let Some(unused) = inputs.keys().find(|name| !used.contains(*name)) {
            return Err(format!("input {unused} goes nowhere: not in path, query or body"));
        }
        for name in &self.same {
            if inputs.get(name).is_none_or(|input| matches!(input, Input::Optional(_))) {
                return Err(format!("same names {name:?}, which is no input that is always given"));
            }
        }
        Ok(())
    }
}

/// Every text in `value` but the names of its fields, to `each`.
fn texts(
    value: &Value,
    each: &mut impl FnMut(&str) -> Result<(), String>,
) -> Result<(), String> {
    match value {
        Value::String(text) => each(text),
        Value::Array(items) => items.iter().try_for_each(|item| texts(item, each)),
        Value::Object(fields) => fields.values().try_for_each(|field| texts(field, each)),
        _ => Ok(()),
    }
}

/// Whether every number in `value` is one that each side that shows or sends it can hold.
fn exact(value: &Value) -> bool {
    match value {
        // A number that lost digits when it was read has all of the 16 or 17 that fit.
        Value::Number(number) => {
            let said = number.to_string();
            let said = said.split('e').next().unwrap_or_default().trim_end_matches(".0");
            let digits = said.trim_start_matches(['-', '0', '.']);
            digits.bytes().filter(u8::is_ascii_digit).count() <= 15
        }
        Value::Array(items) => items.iter().all(exact),
        Value::Object(fields) => fields.values().all(exact),
        _ => true,
    }
}

fn is_flat(body: &Value) -> bool {
    let plain = |value: &Value| !value.is_object() && !value.is_array() && !value.is_null();
    body.as_object().is_some_and(|fields| fields.values().all(plain))
}

impl Connection {
    /// Checks all of it but its address and its key's name, which every connector's are.
    pub fn check(&self) -> Result<(), String> {
        let shown = |c: char| !c.is_control() && !hides(c);
        let count = self.title.chars().count();
        if self.title.trim().is_empty() || count > TITLE_MAX || !self.title.chars().all(shown) {
            return Err(format!("title is the service's name, {TITLE_MAX} characters at most"));
        }
        let visible = |text: &str| text.chars().all(|c| c == ' ' || c.is_ascii_graphic());
        let mut names = std::collections::BTreeSet::new();
        for (name, value) in &self.headers {
            if !names.insert(name.to_ascii_lowercase()) {
                return Err(format!("the header {name} is there twice"));
            }
            if OWN_HEADERS.contains(&name.to_ascii_lowercase().as_str()) {
                return Err(format!("the host sets the header {name} by itself"));
            }
            if !crate::connectors::is_header_name(name) || !visible(value) {
                return Err(format!("header {name:?} is no header, or its value holds odd signs"));
            }
        }
        match &self.sign_in {
            Some(SignIn::Header { name, prefix, .. }) => {
                let twice = self.headers.keys().any(|known| known.eq_ignore_ascii_case(name));
                let held = OWN_HEADERS[1..].contains(&name.to_ascii_lowercase().as_str());
                if !crate::connectors::is_header_name(name) || !visible(prefix) || twice || held {
                    return Err(format!("sign_in: {name:?} is no header a key can go in"));
                }
            }
            Some(SignIn::Basic { user: Some(user), .. })
                if user.contains(':') || !user.chars().all(shown) =>
            {
                return Err("sign_in: a user holds no ':' and no control character".into());
            }
            Some(SignIn::Query { name, .. }) => {
                let taken = self.requests.values().any(|request| request.query.contains_key(name));
                if name.is_empty() || !visible(name) || taken {
                    return Err(format!("sign_in: {name:?} is no parameter a key can go in"));
                }
            }
            _ => {}
        }
        if self.requests.is_empty() || self.requests.len() > REQUESTS_MAX {
            return Err(format!("requests names 1 to {REQUESTS_MAX} requests"));
        }
        for (name, request) in &self.requests {
            let fits = name.len() <= NAME_MAX
                && name.starts_with(|c: char| c.is_ascii_lowercase())
                && name.bytes().all(|b| {
                    b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'
                });
            if !fits {
                return Err(format!(
                    "request {name:?}: a name takes lowercase letters, digits and '-', starts \
                     with a letter, and is {NAME_MAX} characters at most"
                ));
            }
            request.check().map_err(|why| format!("request {name}: {why}"))?;
            let odd = |takes: &Takes| matches!(takes, Takes::OneOf(words)
                if words.one_of.len() > WORDS_MAX
                    || !words.one_of.iter().all(|word| is_plain_word(word)));
            if self.worked_out && request.input.values().any(odd) {
                return Err(format!(
                    "request {name}: one_of has {WORDS_MAX} words at most, each of letters, \
                     digits, '.', '_' and '-', without a space, {WORD_MAX} characters at most"
                ));
            }
        }
        Ok(())
    }
}

fn is_plain_word(word: &str) -> bool {
    let plain = |b: u8| b.is_ascii_alphanumeric() || b"._-".contains(&b);
    !word.is_empty() && word.len() <= WORD_MAX && word.bytes().all(plain)
}

/// Every request of the connections in `connectors` as an action, by `<connection>.<request>`:
/// those that read, which `look_up` makes, and those that change.
fn all(connectors: &BTreeMap<String, Connector>) -> impl Iterator<Item = Action> {
    connectors
        .iter()
        .filter_map(|(name, connector)| match connector {
            Connector::Api(connection) => Some((name, connection)),
            _ => None,
        })
        .flat_map(|(name, connection)| {
            connection.requests.iter().map(move |(request, asked)| Action {
                id: format!("{name}.{request}"),
                description: format!("{} ({})", asked.what, connection.title),
                input: asked.inputs(),
                hosts: Vec::new(),
                effect: asked.effect,
                default: asked.policy.unwrap_or(Policy::Ask),
                rules: Vec::new(),
                verify: None,
                idempotent: false,
                auto_when_tainted: asked.auto_when_tainted,
                runner: Runner::Api {
                    connector: name.clone(),
                    connection: Box::new(connection.clone()),
                    request: Box::new(asked.clone()),
                },
            })
        })
}

/// What `look_up` reads, by the id a bot's `reach.reads` names: the requests that read, and each
/// mailbox.
pub fn reads(connectors: &BTreeMap<String, Connector>) -> BTreeMap<String, Action> {
    let requests = all(connectors).filter(|action| action.effect == Effect::Read);
    let mailboxes = connectors.iter().filter_map(|(name, connector)| match connector {
        Connector::Mail(mailbox) => Some(looking::read(name, mailbox)),
        _ => None,
    });
    requests.chain(mailboxes).map(|action| (action.id.clone(), action)).collect()
}

/// The requests that change, which are actions of the host's own.
pub fn changes(connectors: &BTreeMap<String, Connector>) -> Vec<Action> {
    all(connectors).filter(|action| action.effect != Effect::Read).collect()
}

/// A request that reads, as a bot and its owner see it: what it is for, where it asks, and what
/// it takes.
pub fn display(read: &Action) -> String {
    if let Runner::Mailbox { mailbox, .. } = &read.runner {
        return looking::display(mailbox);
    }
    let Runner::Api { connection, request, .. } = &read.runner else {
        return read.description.clone();
    };
    let base = connection.url.trim_end_matches('/');
    let takes = read.takes();
    format!("{}: GET {base}{}; input {takes}", read.description, request.path)
}

/// `action` as a bot's instructions say it. What was worked out from the web says nothing of its
/// own there: no page may write a bot's instructions.
pub fn told(action: &Action) -> String {
    match &action.runner {
        Runner::Api { connection, .. } if connection.worked_out => {
            let effect = serde_json::to_value(action.effect).unwrap_or_default();
            let effect = effect.as_str().unwrap_or_default();
            format!("{effect}, at {}; input {}", connection.title, action.takes())
        }
        Runner::Api { .. } if action.effect == Effect::Read => display(action),
        // All it takes may be left out, so saying that of each would fill the line.
        Runner::Mailbox { .. } => format!(
            "{}; input, all optional: mail, folder, file, from, to, subject, words, any; since, \
             before: a day like 2026-12-31",
            action.description
        ),
        _ => action.summary(),
    }
}

#[cfg(test)]
pub(crate) mod tests;
