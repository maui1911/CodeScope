//! The read commands a bot may run: argv templates from `reads.json` with typed slots, and the
//! shell-word splitting a command must pass before it is matched. See `docs/bots/security.md` §4.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Result, bail};
use serde::Deserialize;

use crate::config::BotReach;

/// The bot's home inside its sandbox: its folder, read-only.
pub const HOME: &str = "/bot";

/// The case's scratch directory inside the sandbox, the one place a bot writes.
pub const WORK: &str = "/work";

/// Where the host puts a file the bot asked for, which the bot only reads.
pub use crate::files::FILES;

/// The largest `{lines}` a template takes.
pub const MAX_LINES: u32 = 1000;

const MAX_SLOT: usize = 2048;

const ECHOED: usize = 80;

const AFTER_SSH: &str = "after ssh a word takes letters, digits and ._/:=@%+,- only, because \
                         ssh joins the words and the server's shell splits them again";

/// What a slot in a template takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Slot {
    /// A host name that one of the bot's `reach.ssh` patterns matches.
    Host,
    /// A container name: `[a-z0-9][a-z0-9_.-]*`.
    Container,
    /// A line count from 1 to [`MAX_LINES`].
    Lines,
    /// An `https` URL on a host that one of the bot's `reach.http` patterns matches.
    Url,
    /// A path that resolves inside [`HOME`] or [`WORK`]; a relative one is taken from [`WORK`].
    Path,
    /// Any text, such as a search pattern.
    Pattern,
    /// A systemd unit name.
    Unit,
}

impl Slot {
    /// The slot named `{name}` in a template.
    pub fn parse(name: &str) -> Option<Slot> {
        Some(match name {
            "host" => Slot::Host,
            "container" => Slot::Container,
            "lines" => Slot::Lines,
            "url" => Slot::Url,
            "path" => Slot::Path,
            "pattern" => Slot::Pattern,
            "unit" => Slot::Unit,
            _ => return None,
        })
    }

    /// The name a template writes it with.
    pub fn name(self) -> &'static str {
        match self {
            Slot::Host => "host",
            Slot::Container => "container",
            Slot::Lines => "lines",
            Slot::Url => "url",
            Slot::Path => "path",
            Slot::Pattern => "pattern",
            Slot::Unit => "unit",
        }
    }

    /// Checks one value against the slot and the bot's reach; `Err` says why it does not fit.
    pub fn check(self, value: &str, reach: &BotReach) -> std::result::Result<(), String> {
        if value.is_empty() {
            return Err("is empty".into());
        }
        if value.starts_with('-') {
            return Err("starts with '-', so it would be read as a flag".into());
        }
        if value.len() > MAX_SLOT || value.chars().any(char::is_control) {
            return Err("is too long or holds a control character".into());
        }
        match self {
            Slot::Host => host_in(value, &reach.ssh, "reach.ssh"),
            Slot::Container => {
                let first = value.as_bytes()[0];
                let fits = (first.is_ascii_lowercase() || first.is_ascii_digit())
                    && value.len() <= 128
                    && value.bytes().all(|b| {
                        b.is_ascii_lowercase() || b.is_ascii_digit() || b"_.-".contains(&b)
                    });
                fits.then_some(())
                    .ok_or_else(|| "is not a container name like api-1".into())
            }
            Slot::Lines => match value.parse::<u32>() {
                Ok(n)
                    if (1..=MAX_LINES).contains(&n)
                        && value.bytes().all(|b| b.is_ascii_digit()) =>
                {
                    Ok(())
                }
                _ => Err(format!("is not a line count from 1 to {MAX_LINES}")),
            },
            Slot::Url => check_url(value, reach),
            Slot::Path => {
                let resolved = resolve(value).ok_or("climbs above /")?;
                if inside(&resolved, HOME) || inside(&resolved, WORK) {
                    Ok(())
                } else {
                    Err(format!("is outside {HOME} and {WORK}"))
                }
            }
            Slot::Pattern => Ok(()),
            Slot::Unit => {
                let first = value.as_bytes()[0];
                let fits = first.is_ascii_alphanumeric()
                    && value.len() <= 256
                    && value
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"@._:-".contains(&b));
                fits.then_some(())
                    .ok_or_else(|| "is not a unit name like nginx.service".into())
            }
        }
    }
}

/// One word of a template: the same text every time, or a slot the bot fills.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Word {
    /// Must be this text.
    Literal(String),
    /// Takes a value of this kind.
    Slot(Slot),
}

/// One read command from `reads.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadTemplate {
    /// What a bot's `reach.reads` calls it.
    pub id: String,
    /// The command's words, the program first.
    pub words: Vec<Word>,
    /// Whether what it prints can hold text from outside, such as a log line or a fetched
    /// page: running it taints the case (`security.md` R6). True unless the owner says not.
    pub outside: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawTemplate {
    id: String,
    argv: Vec<String>,
    outside: Option<bool>,
}

/// Why a command does not fit a template.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mismatch {
    /// The words differ from the template's.
    Shape,
    /// The words fit, but this slot's value does not.
    Slot {
        /// The slot.
        slot: Slot,
        /// The value the command gave it.
        value: String,
        /// Why it does not fit.
        why: String,
    },
}

impl ReadTemplate {
    /// Whether the command runs on a server, through `ssh`, whose shell splits its words again.
    pub fn remote(&self) -> bool {
        matches!(self.words.first(), Some(Word::Literal(program)) if program == "ssh")
    }

    /// Checks `argv` word for word against the template and the bot's reach.
    pub fn check(&self, argv: &[String], reach: &BotReach) -> std::result::Result<(), Mismatch> {
        if argv.len() != self.words.len() {
            return Err(Mismatch::Shape);
        }
        let literals_fit = self.words.iter().zip(argv).all(|(word, value)| match word {
            Word::Literal(text) => text == value,
            Word::Slot(_) => true,
        });
        if !literals_fit {
            return Err(Mismatch::Shape);
        }
        for (word, value) in self.words.iter().zip(argv) {
            if let Word::Slot(slot) = word {
                let fits = if self.remote() && !value.chars().all(is_plain) {
                    Err(format!("holds more than that; {AFTER_SSH}"))
                } else {
                    slot.check(value, reach)
                };
                fits.map_err(|why| Mismatch::Slot {
                    slot: *slot,
                    value: clip(value, ECHOED),
                    why,
                })?;
            }
        }
        Ok(())
    }

    /// The template as a bot reads it: `ssh {host} docker ps`.
    pub fn display(&self) -> String {
        let words: Vec<String> = self
            .words
            .iter()
            .map(|word| match word {
                Word::Literal(text) => quote(text),
                Word::Slot(slot) => format!("{{{}}}", slot.name()),
            })
            .collect();
        words.join(" ")
    }
}

/// Reads `reads.json` at `root`; no file is no templates. An unknown slot, a slot inside a word
/// or as the program, a word no command can type, or a word after `ssh` that is not plain fails
/// the file.
pub fn load(root: &Path) -> Result<BTreeMap<String, ReadTemplate>> {
    if !root.join("reads.json").exists() {
        return Ok(BTreeMap::new());
    }
    let raw: Vec<RawTemplate> = crate::config::read_json(root, "reads.json")?;
    let mut templates = BTreeMap::new();
    for template in raw {
        let at = format!("reads.json: template {:?}", template.id);
        if template.id.trim().is_empty() {
            bail!("reads.json: a template needs an id");
        }
        let Some(program) = template.argv.first() else {
            bail!("{at} has no words");
        };
        if program.contains('{') {
            bail!("{at} starts with a slot; the program is always fixed");
        }
        let mut words = Vec::new();
        for text in &template.argv {
            words.push(parse_word(text).map_err(|why| anyhow::anyhow!("{at}: {why}"))?);
        }
        let parsed = ReadTemplate {
            id: template.id.clone(),
            words,
            outside: template.outside.unwrap_or(true),
        };
        for word in &parsed.words {
            let Word::Literal(text) = word else { continue };
            if !typeable(text) {
                bail!("{at}: {text:?} is a word no command can type as one shell word");
            }
            if parsed.remote() && !text.chars().all(is_plain) {
                bail!("{at}: {text:?} follows ssh; {AFTER_SSH}");
            }
        }
        if templates.insert(template.id, parsed).is_some() {
            bail!("{at} appears twice");
        }
    }
    Ok(templates)
}

fn parse_word(text: &str) -> std::result::Result<Word, String> {
    let slot_name = text.strip_prefix('{').and_then(|t| t.strip_suffix('}'));
    if let Some(name) =
        slot_name.filter(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_lowercase()))
    {
        return Slot::parse(name)
            .map(Word::Slot)
            .ok_or_else(|| format!("{{{name}}} is not a slot the host knows"));
    }
    let mut literal = String::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '{' | '}' if chars.peek() == Some(&c) => {
                chars.next();
                literal.push(c);
            }
            '{' | '}' => {
                return Err(format!(
                    "{text:?} holds a slot inside a word; a slot is a whole word, and a brace in \
                     a literal is written twice"
                ));
            }
            other => literal.push(other),
        }
    }
    if literal.is_empty() {
        return Err("an empty word".into());
    }
    Ok(Word::Literal(literal))
}

fn typeable(text: &str) -> bool {
    !text.is_empty()
        && !text.contains(['\n', '\0'])
        && (!text.contains('\'') || !text.contains(['"', '$', '`', '\\', '!']))
}

fn quote(text: &str) -> String {
    if text.chars().all(is_plain) {
        text.to_string()
    } else if !text.contains('\'') {
        format!("'{text}'")
    } else {
        format!("\"{text}\"")
    }
}

/// `text` cut to `max` characters, with `…` when it was longer.
pub fn clip(text: &str, max: usize) -> String {
    let mut short: String = text.chars().take(max).collect();
    if short.len() < text.len() {
        short.push('…');
    }
    short
}

/// Splits a command into words as a POSIX shell would, refusing everything a shell would act on
/// rather than pass along: operators, expansions, redirections, globs, comments, escapes.
pub fn split(command: &str) -> std::result::Result<Vec<String>, String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut in_word = false;
    let mut chars = command.chars();
    while let Some(c) = chars.next() {
        match c {
            ' ' | '\t' => {
                if in_word {
                    words.push(std::mem::take(&mut word));
                    in_word = false;
                }
            }
            '\'' => {
                in_word = true;
                loop {
                    match chars.next() {
                        Some('\'') => break,
                        Some('\n' | '\0') => return Err(refused("a line break or NUL")),
                        Some(inner) => word.push(inner),
                        None => return Err("a quote is never closed".into()),
                    }
                }
            }
            '"' => {
                in_word = true;
                loop {
                    match chars.next() {
                        Some('"') => break,
                        Some(inner @ ('$' | '`' | '\\' | '!' | '\n' | '\0')) => {
                            return Err(refused(&format!("{inner:?} inside double quotes")));
                        }
                        Some(inner) => word.push(inner),
                        None => return Err("a quote is never closed".into()),
                    }
                }
            }
            plain if is_plain(plain) => {
                in_word = true;
                word.push(plain);
            }
            other => return Err(refused(&format!("{other:?}"))),
        }
    }
    if in_word {
        words.push(word);
    }
    if words.is_empty() {
        return Err("the command is empty".into());
    }
    Ok(words)
}

fn refused(what: &str) -> String {
    format!(
        "it holds {what}, which a shell would act on; run one read command, with nothing around it"
    )
}

/// Whether a shell passes `c` along as it is, outside quotes.
pub fn is_plain(c: char) -> bool {
    c.is_ascii_alphanumeric() || "._/:=@%+,-".contains(c)
}

/// The path `/`-normalized, a relative one taken from [`WORK`]; `None` when `..` climbs above `/`.
pub fn resolve(path: &str) -> Option<String> {
    if path.contains('\0') {
        return None;
    }
    let joined = if path.starts_with('/') {
        path.to_string()
    } else {
        format!("{WORK}/{path}")
    };
    let mut parts: Vec<&str> = Vec::new();
    for part in joined.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            name => parts.push(name),
        }
    }
    Some(format!("/{}", parts.join("/")))
}

/// Whether the resolved `path` is `root` or below it.
pub fn inside(path: &str, root: &str) -> bool {
    path == root
        || path
            .strip_prefix(root)
            .is_some_and(|rest| rest.starts_with('/'))
}

fn host_in(value: &str, patterns: &[String], field: &str) -> std::result::Result<(), String> {
    if !is_host_name(value) {
        return Err("is not a host name in lower case".into());
    }
    if patterns.iter().any(|pattern| host_matches(pattern, value)) {
        Ok(())
    } else {
        Err(format!("is not in your {field}"))
    }
}

pub(crate) fn is_host_name(value: &str) -> bool {
    value.len() <= 253
        && value.split('.').all(|label| {
            let bytes = label.as_bytes();
            !bytes.is_empty()
                && bytes.len() <= 63
                && bytes[0] != b'-'
                && bytes[bytes.len() - 1] != b'-'
                && bytes
                    .iter()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
        })
}

fn check_url(value: &str, reach: &BotReach) -> std::result::Result<(), String> {
    let Some(rest) = value.strip_prefix("https://") else {
        return Err("is not an https URL".into());
    };
    if value
        .chars()
        .any(|c| c.is_whitespace() || "\"<>\\^`{|}[]".contains(c))
    {
        return Err("holds a character a URL does not take as is".into());
    }
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..end];
    if authority.contains('@') {
        return Err("names a user before the host".into());
    }
    let host = match authority.rsplit_once(':') {
        Some((host, "443")) => host,
        Some(_) => return Err("names a port other than 443, the one reach.http opens".into()),
        None => authority,
    };
    host_in(host, &reach.http, "reach.http")
}

/// Whether `host` matches `pattern` label by label, so a pattern names as many labels as the
/// host: `*` stands for any run of characters within one label, `?` for one character.
pub fn host_matches(pattern: &str, host: &str) -> bool {
    let (pattern, host): (Vec<&str>, Vec<&str>) =
        (pattern.split('.').collect(), host.split('.').collect());
    pattern.len() == host.len() && pattern.iter().zip(&host).all(|(p, h)| glob(p, h))
}

/// Whether a bot's reach may hold `pattern`: a host name in lower case whose first label alone
/// may hold `*` and `?`.
pub fn is_host_pattern(pattern: &str) -> bool {
    let (first, rest) = match pattern.split_once('.') {
        Some((first, rest)) => (first, Some(rest)),
        None => (pattern, None),
    };
    is_host_name(&first.replace(['*', '?'], "a")) && rest.is_none_or(is_host_name)
}

fn glob(pattern: &str, text: &str) -> bool {
    let (p, t): (Vec<char>, Vec<char>) = (pattern.chars().collect(), text.chars().collect());
    let (mut pi, mut ti) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while ti < t.len() {
        if pi < p.len() && p[pi] == '*' {
            star = Some((pi, ti));
            pi += 1;
        } else if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if let Some((star_p, star_t)) = star {
            pi = star_p + 1;
            ti = star_t + 1;
            star = Some((star_p, star_t + 1));
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|c| *c == '*')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reach() -> BotReach {
        BotReach {
            ssh: vec!["web-*".into(), "db-1".into()],
            http: vec!["*.example.com".into()],
            reads: Vec::new(),
            bots: Vec::new(),
            code: Vec::new(),
        }
    }

    fn template(argv: &[&str]) -> ReadTemplate {
        ReadTemplate {
            id: "t".into(),
            words: argv.iter().map(|w| parse_word(w).unwrap()).collect(),
            outside: true,
        }
    }

    fn words(command: &str) -> Vec<String> {
        split(command).unwrap()
    }

    #[test]
    fn a_command_splits_into_words_the_way_a_shell_would() {
        assert_eq!(
            words("ssh web-1 docker ps"),
            ["ssh", "web-1", "docker", "ps"]
        );
        assert_eq!(
            words("  rg  -n -- 'a|b c' /work "),
            ["rg", "-n", "--", "a|b c", "/work"]
        );
        assert_eq!(
            words("rg -n -- \"oom kill\"x /bot"),
            ["rg", "-n", "--", "oom killx", "/bot"]
        );
        assert_eq!(words("rg ''"), ["rg", ""]);
    }

    #[test]
    fn anything_a_shell_would_act_on_is_refused() {
        for command in [
            "ssh web-1 docker ps | sh",
            "ssh web-1 docker ps; rm -rf /",
            "ssh web-1 docker ps && reboot",
            "curl $URL",
            "curl `id`",
            "cat < /etc/passwd",
            "echo x > /work/a",
            "(ssh web-1 docker ps)",
            "rg x /work/*",
            "rg x /work/?",
            "rg x /work/[ab]",
            "rg x ~",
            "rg x {a,b}",
            "ssh web-1 docker ps # comment",
            "rg a\\ b",
            "rg \"$HOME\"",
            "rg \"a\\\"b\"",
            "rg 'unclosed",
            "rg \"unclosed",
            "ssh web-1\ndocker ps",
            "rg 'a\nb'",
            "",
            "   ",
        ] {
            assert!(split(command).is_err(), "{command:?} was split");
        }
    }

    #[test]
    fn templates_name_known_slots_as_whole_words() {
        let root = tempfile::tempdir().unwrap();
        let write = |text: &str| std::fs::write(root.path().join("reads.json"), text).unwrap();
        write(
            r#"[ { "id": "logs",
                   "argv": ["ssh", "{host}", "docker", "logs", "--tail", "{lines}",
                            "{container}"] } ]"#,
        );
        let loaded = load(root.path()).unwrap();
        assert_eq!(
            loaded["logs"].display(),
            "ssh {host} docker logs --tail {lines} {container}"
        );
        for (bad, says) in [
            (
                r#"[ { "id": "x", "argv": ["ssh", "{hostname}"] } ]"#,
                "not a slot the host knows",
            ),
            (
                r#"[ { "id": "x", "argv": ["ssh", "u@{host}"] } ]"#,
                "inside a word",
            ),
            (
                r#"[ { "id": "x", "argv": ["{path}"] } ]"#,
                "starts with a slot",
            ),
            (r#"[ { "id": "x", "argv": [] } ]"#, "has no words"),
            (
                r#"[ { "id": "x", "argv": ["a"] }, { "id": "x", "argv": ["b"] } ]"#,
                "twice",
            ),
            (
                r#"[ { "id": "x", "argv": ["a"], "shell": true } ]"#,
                "unknown field",
            ),
        ] {
            write(bad);
            let error = format!("{:#}", load(root.path()).unwrap_err());
            assert!(error.contains(says), "{bad}: {error}");
        }
        let empty = tempfile::tempdir().unwrap();
        assert!(load(empty.path()).unwrap().is_empty());
    }

    #[test]
    fn a_command_fits_a_template_only_word_for_word() {
        let logs = template(&[
            "ssh",
            "{host}",
            "docker",
            "logs",
            "--tail",
            "{lines}",
            "{container}",
        ]);
        let fits = |command: &str| logs.check(&words(command), &reach());
        assert_eq!(fits("ssh web-2 docker logs --tail 200 api-1"), Ok(()));
        assert_eq!(fits("ssh db-1 docker logs --tail 1000 api_1.x"), Ok(()));
        assert_eq!(
            fits("ssh web-2 docker logs --tail 200 api-1 extra"),
            Err(Mismatch::Shape)
        );
        assert_eq!(
            fits("ssh web-2 docker rm --tail 200 api-1"),
            Err(Mismatch::Shape)
        );
        assert_eq!(
            fits("ssh -oProxyCommand=sh web-2 docker logs --tail 200"),
            Err(Mismatch::Shape)
        );
        for (command, slot) in [
            ("ssh db-2 docker logs --tail 200 api-1", Slot::Host),
            ("ssh Web-2 docker logs --tail 200 api-1", Slot::Host),
            (
                "ssh -oProxyCommand=x docker logs --tail 200 api-1",
                Slot::Host,
            ),
            ("ssh web-2 docker logs --tail 1001 api-1", Slot::Lines),
            ("ssh web-2 docker logs --tail 0 api-1", Slot::Lines),
            ("ssh web-2 docker logs --tail +5 api-1", Slot::Lines),
            ("ssh web-2 docker logs --tail 200 Api", Slot::Container),
            ("ssh web-2 docker logs --tail 200 -a", Slot::Container),
        ] {
            match fits(command) {
                Err(Mismatch::Slot { slot: got, .. }) => assert_eq!(got, slot, "{command}"),
                other => panic!("{command}: {other:?}"),
            }
        }
    }

    #[test]
    fn a_url_slot_takes_https_on_a_host_in_reach() {
        let check = |url: &str| Slot::Url.check(url, &reach());
        assert_eq!(check("https://api.example.com/health?x=1"), Ok(()));
        assert_eq!(check("https://api.example.com:443/health"), Ok(()));
        for bad in [
            "http://api.example.com/",
            "https://example.org/",
            "https://evil.com/.example.com",
            "https://user@api.example.com/",
            "https://api.example.com:x/",
            "https://api.example.com:8443/",
            "https://a.b.example.com/",
            "https://api.example.com/{a,b}",
            "https://api.example.com/[1-9]",
            "https://API.example.com/",
            "file:///etc/passwd",
        ] {
            assert!(check(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_path_slot_stays_inside_the_home_and_work() {
        let check = |path: &str| Slot::Path.check(path, &reach());
        for good in [
            "/bot",
            "/bot/skills/a.md",
            "/work/x/../y",
            "notes.md",
            "./a",
            "/work",
        ] {
            assert_eq!(check(good), Ok(()), "{good}");
        }
        for bad in [
            "/etc/passwd",
            "/work/../etc",
            "/workshop",
            "../etc",
            "/",
            "/proc/self/environ",
        ] {
            assert!(check(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn other_slots_check_their_own_shape() {
        let r = reach();
        assert_eq!(Slot::Unit.check("nginx.service", &r), Ok(()));
        assert_eq!(Slot::Unit.check("getty@tty1.service", &r), Ok(()));
        assert!(Slot::Unit.check("a b", &r).is_err());
        assert_eq!(Slot::Pattern.check("oom|kill.*", &r), Ok(()));
        assert!(Slot::Pattern.check("--pre=sh", &r).is_err());
        assert!(Slot::Pattern.check("", &r).is_err());
    }

    #[test]
    fn a_host_pattern_matches_a_whole_name_one_label_at_a_time() {
        assert!(host_matches("web-*", "web-1"));
        assert!(host_matches("web-*.internal", "web-1.internal"));
        assert!(host_matches("*.example.com", "status.example.com"));
        assert!(host_matches("db-?", "db-1"));
        assert!(!host_matches("web-*", "web-1.internal"));
        assert!(!host_matches("web-*", "web-x.attacker.example"));
        assert!(!host_matches("*.example.com", "a.b.example.com"));
        assert!(!host_matches("*.example.com", "example.com"));
        assert!(!host_matches("web-*", "xweb-1"));
        assert!(!host_matches("db-?", "db-10"));
        assert!(glob("*", "*a"));
        assert!(glob("a*", "a*b"));
        assert!(glob("*b", "?b"));
    }

    #[test]
    fn a_reach_holds_wildcards_in_the_first_label_only() {
        for good in ["web-*", "db-1", "*.example.com", "web-?.internal", "*"] {
            assert!(is_host_pattern(good), "{good}");
        }
        for bad in ["web.*", "*.*", "a.*.example.com", "Web-*", "-*", "web-*.", "", "a b"] {
            assert!(!is_host_pattern(bad), "{bad}");
        }
    }

    fn load_one(argv: &str) -> std::result::Result<ReadTemplate, String> {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(
            root.path().join("reads.json"),
            format!(r#"[ {{ "id": "t", "argv": {argv} }} ]"#),
        )
        .unwrap();
        load(root.path())
            .map(|mut t| t.remove("t").unwrap())
            .map_err(|e| format!("{e:#}"))
    }

    #[test]
    fn a_read_brings_in_outside_text_unless_the_owner_says_it_does_not() {
        let logs = load_one(r#"["ssh", "{host}", "docker", "logs", "{container}"]"#).unwrap();
        assert!(logs.outside, "a template that says nothing");
        let ps = load_one(r#"["ssh", "{host}", "docker", "ps"], "outside": false"#).unwrap();
        assert!(!ps.outside);
        let said = load_one(r#"["free", "-m"], "outside": "no""#).unwrap_err();
        assert!(said.contains("outside") || said.contains("boolean"), "{said}");
    }

    #[test]
    fn a_word_after_ssh_is_plain_so_the_server_splits_it_the_same() {
        for (argv, says) in [
            (
                r#"["ssh", "{host}", "uptime", "--since", "1 hour ago"]"#,
                "follows ssh",
            ),
            (
                r#"["ssh", "{host}", "docker", "inspect", "--format", "{{.State}}"]"#,
                "follows ssh",
            ),
        ] {
            let error = load_one(argv).unwrap_err();
            assert!(error.contains(says), "{argv}: {error}");
        }
        let grep = load_one(r#"["ssh", "{host}", "journalctl", "--grep", "{pattern}"]"#).unwrap();
        assert!(grep.remote());
        let fits = |command: &str| grep.check(&split(command).unwrap(), &reach());
        assert_eq!(fits("ssh web-1 journalctl --grep oom"), Ok(()));
        for command in [
            "ssh web-1 journalctl --grep 'oom; reboot'",
            "ssh web-1 journalctl --grep 'out of memory'",
            "ssh web-1 journalctl --grep '--output=json'",
            "ssh web-1 journalctl --grep 'a|b'",
        ] {
            assert!(
                matches!(fits(command), Err(Mismatch::Slot { .. })),
                "{command}"
            );
        }
    }

    #[test]
    fn a_literal_takes_doubled_braces_and_shows_its_quotes() {
        let inspect = load_one(
            r#"["docker", "inspect", "--format", "{{.State.Health.Status}}", "{container}"]"#,
        )
        .unwrap();
        let shown = inspect.display();
        assert_eq!(
            shown,
            "docker inspect --format '{.State.Health.Status}' {container}"
        );
        let typed = shown.replace("{container}", "api-1");
        assert_eq!(inspect.check(&split(&typed).unwrap(), &reach()), Ok(()));
        let since = load_one(r#"["journalctl", "--since", "1 hour ago"]"#).unwrap();
        assert_eq!(since.display(), "journalctl --since '1 hour ago'");
        assert_eq!(
            since.check(&split(&since.display()).unwrap(), &reach()),
            Ok(())
        );
        let apostrophe = load_one(r#"["echo", "it's"]"#).unwrap();
        assert_eq!(apostrophe.display(), "echo \"it's\"");
        for (argv, says) in [
            (r#"["echo", "a}b"]"#, "written twice"),
            (r#"["echo", "it's \"$x\""]"#, "no command can type"),
            (r#"["echo", "a\nb"]"#, "no command can type"),
        ] {
            let error = load_one(argv).unwrap_err();
            assert!(error.contains(says), "{argv}: {error}");
        }
    }

    #[test]
    fn a_mismatch_carries_the_value_only_in_part() {
        let logs = template(&["rg", "{path}"]);
        let long = format!("/etc/{}", "a".repeat(10_000));
        match logs.check(&["rg".to_string(), long], &reach()) {
            Err(Mismatch::Slot { value, .. }) => assert!(value.chars().count() <= 81),
            other => panic!("{other:?}"),
        }
    }
}
