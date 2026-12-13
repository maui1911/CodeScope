//! A proposal on an ask, as CodeScope shows it (`docs/bots/host-api.md` §5): the action with
//! its exact command, where it runs, the check the host ran first, and where it stands. The
//! host sends it as JSON on the ask; this reads it once, clipped, so drawing it is plain.

use serde_json::{Map, Value};

use crate::bots::clip;

const LABEL_MAX: usize = 80;
const COMMAND_MAX: usize = 600;
/// The lines of a check's output an ask shows.
const CHECK_LINES: usize = 60;
const CHECK_MAX: usize = 6_000;
/// The characters of a commit an ask shows.
const COMMIT_SHOWN: usize = 12;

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
        })
    }

    /// Whether choosing its option now approves it.
    pub fn approvable(&self) -> bool {
        self.standing == Standing::Open && !self.hash.is_empty()
    }

    /// Whether the owner can still edit it.
    pub fn editable(&self) -> bool {
        matches!(self.standing, Standing::Open | Standing::Checking | Standing::CheckFailed)
    }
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
