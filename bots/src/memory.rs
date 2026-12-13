//! A bot's memory: lasting facts, one per line, in `MEMORY.md` and `memory/<topic>.md` of its
//! folder in the bots repo. The host checks a fact before it keeps it, commits it as the bot, and
//! holds back what a tainted case teaches. See `docs/bots/README.md` §5.7 and `security.md` R6.

use anyhow::Result;
use rusqlite::{Connection, params};
use serde_json::json;

use crate::git::{Author, Change, Git};
use crate::reads::clip;
use crate::store::{self, case_ref, wake_ref};
use crate::time::{self, Millis};
use crate::{wire, written};

pub mod owner;
pub mod nightly;
pub mod tidy;

/// The longest fact, in characters.
pub const FACT_MAX: usize = 300;

/// The most lines one memory file holds, its held facts counted in: a wake loads the first 200
/// lines of `MEMORY.md`.
pub const LINES_PER_FILE: usize = 200;

/// The most changes one wake may leave held for the owner.
pub const HELD_PER_WAKE: i64 = 10;

const TOPIC_MAX: usize = 40;
const SOURCE: &str = " · from: ";

/// Who changes a bot's memory, and from which wake.
#[derive(Debug, Clone, Copy)]
pub struct Writer<'a> {
    /// The bot's id: its folder in the bots repo.
    pub bot: &'a str,
    /// The bot's name, as the commits' author.
    pub name: &'a str,
    /// The case the wake works on; the source of what it remembers.
    pub case: i64,
    /// The wake.
    pub wake: i64,
    /// Whether the case has had outside text, so its changes wait for the owner.
    pub tainted: bool,
    /// The host-tool call, when it has an id.
    pub call: Option<&'a str>,
    /// The owner's device that accepted a held change, `codescope:d_1`, when one did.
    pub owner: Option<&'a str>,
}

/// What a change of memory came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// Committed to the bots repo, as this commit.
    Committed(String),
    /// Held for the owner, as this pending change; `m_<id>` outside.
    Held(i64),
    /// Memory already was that way.
    Unchanged,
    /// Refused, with why, for the bot.
    Refused(String),
}

/// A change of memory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// A fact added.
    Remember,
    /// A fact dropped.
    Forget,
}

impl Kind {
    fn as_str(self) -> &'static str {
        match self {
            Kind::Remember => "remember",
            Kind::Forget => "forget",
        }
    }
}

/// One fact as it stands on a line of a memory file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fact<'a> {
    /// What the fact says.
    pub text: &'a str,
    /// The day it was remembered, `2026-12-11`; none on a line the owner wrote without one.
    pub date: Option<&'a str>,
    /// Where it came from: `owner`, or the case, `c_41`; none on a line the owner wrote bare.
    pub source: Option<&'a str>,
}

impl Fact<'_> {
    /// Whether a bot wrote it, from a case, so a bot may drop it.
    pub fn from_a_case(&self) -> bool {
        self.source
            .is_some_and(|s| store::parse_ref("c", s).is_some())
    }
}

/// The fact on `line`, a `- ` item of a memory file; other lines state none.
pub fn parse(line: &str) -> Option<Fact<'_>> {
    let body = line.trim_end_matches(['\n', '\r']).strip_prefix("- ")?;
    let (rest, source) = match body.rsplit_once(SOURCE) {
        Some((rest, source)) => (rest, Some(source.trim())),
        None => (body, None),
    };
    let (text, date) = match rest.rsplit_once(" · ") {
        Some((text, date)) if is_date(date) => (text, Some(date)),
        _ => (rest, None),
    };
    Some(Fact {
        text: text.trim(),
        date,
        source,
    })
}

fn is_date(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.len() == 10
        && bytes.iter().enumerate().all(|(at, b)| match at {
            4 | 7 => *b == b'-',
            _ => b.is_ascii_digit(),
        })
}

/// Refuses a fact that R6 keeps out of memory: what `written::line` refuses, and a `from:`, with
/// which only the host marks a fact's source.
pub fn check(fact: &str) -> Result<(), String> {
    written::line(fact, "The fact", FACT_MAX)?;
    if written::names_a_source(fact) {
        return Err(
            "The fact holds \"from:\", which marks where a fact came from; the host \
                    writes that itself"
                .into(),
        );
    }
    Ok(())
}

/// The memory file a topic's facts go to, in the bot's folder: `MEMORY.md` without a topic.
pub fn file(topic: Option<&str>) -> Result<String, String> {
    let Some(topic) = topic else {
        return Ok("MEMORY.md".into());
    };
    let named = !topic.is_empty()
        && topic.len() <= TOPIC_MAX
        && topic
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && topic != "archive";
    if !named {
        return Err(format!(
            "{:?} is not a topic: it takes up to {TOPIC_MAX} lowercase letters, digits and \
             '-', and is not \"archive\"",
            clip(topic, TOPIC_MAX)
        ));
    }
    Ok(format!("memory/{topic}.md"))
}

/// Adds `fact` to the bot's memory, or holds it for the owner when the case is tainted.
pub fn remember(
    conn: &Connection,
    git: &Git,
    by: &Writer,
    topic: Option<&str>,
    fact: &str,
    now: Millis,
) -> Result<Outcome> {
    let fact = fact.trim();
    let fact = fact.strip_prefix("- ").unwrap_or(fact).trim_start();
    if let Err(why) = check(fact) {
        return Ok(Outcome::Refused(why));
    }
    let file = match file(topic) {
        Ok(file) => file,
        Err(why) => return Ok(Outcome::Refused(why)),
    };
    let _writing = git.writing();
    if let Some(commit) = done_before(git, by)? {
        return logged(conn, by, Kind::Remember, &file, commit, now);
    }
    let path = format!("bots/{}/{file}", by.bot);
    let head = git.head()?;
    let mut content = git.read(&head, &path)?.unwrap_or_default();
    if content.lines().filter_map(parse).any(|f| f.text == fact) {
        return Ok(Outcome::Unchanged);
    }
    let held: i64 = conn.query_row(
        "SELECT COUNT(*) FROM memory_pending
         WHERE bot = ?1 AND file = ?2 AND change = 'remember' AND status = 'pending'",
        params![by.bot, file],
        |row| row.get(0),
    )?;
    let lines = content.lines().count() + usize::try_from(held).unwrap_or(usize::MAX);
    if lines >= LINES_PER_FILE {
        return Ok(Outcome::Refused(format!(
            "{file} holds {LINES_PER_FILE} lines with the facts waiting for the owner, the most \
             it takes; forget one that no longer holds, or put the details in a topic"
        )));
    }
    if by.tainted {
        return hold(conn, by, Kind::Remember, &file, fact, now);
    }
    if !content.is_empty() && !content.ends_with('\n') {
        content.push('\n');
    }
    content.push_str(&format!(
        "- {fact} · {}{SOURCE}{}\n",
        &time::rfc3339(now)[..10],
        case_ref(by.case)
    ));
    let edit = Edit {
        kind: Kind::Remember,
        file: &file,
        head: &head,
        content: &content,
        fact,
    };
    let commit = commit(git, by, &edit, now)?;
    logged(conn, by, Kind::Remember, &file, commit, now)
}

/// Drops a fact a bot remembered from the bot's memory, or holds that for the owner when the case
/// is tainted. `fact` is its text, or its whole line.
pub fn forget(
    conn: &Connection,
    git: &Git,
    by: &Writer,
    topic: Option<&str>,
    fact: &str,
    now: Millis,
) -> Result<Outcome> {
    let file = match file(topic) {
        Ok(file) => file,
        Err(why) => return Ok(Outcome::Refused(why)),
    };
    let given = fact.trim();
    let bare = given.strip_prefix("- ").unwrap_or(given).trim_start();
    let line = format!("- {bare}");
    let parsed = parse(&line).map_or(bare, |f| f.text);
    let reads = |text: &str| [given, bare, parsed].contains(&text);
    let _writing = git.writing();
    if let Some(commit) = done_before(git, by)? {
        return logged(conn, by, Kind::Forget, &file, commit, now);
    }
    let path = format!("bots/{}/{file}", by.bot);
    let head = git.head()?;
    let content = git.read(&head, &path)?.unwrap_or_default();
    let lines: Vec<&str> = content.split_inclusive('\n').collect();
    let Some((at, found)) = lines
        .iter()
        .enumerate()
        .find_map(|(at, line)| parse(line).filter(|f| reads(f.text)).map(|f| (at, f)))
    else {
        if let Err(why) = written::line(given, "The fact", 2 * FACT_MAX) {
            return Ok(Outcome::Refused(why));
        }
        return Ok(Outcome::Refused(format!(
            "{file} has no fact that reads {:?}; give it as it stands",
            clip(bare, 80)
        )));
    };
    if !found.from_a_case() {
        return Ok(Outcome::Refused(
            "The owner wrote that fact, so it is theirs to drop; ask them if it no longer holds"
                .into(),
        ));
    }
    if by.tainted {
        return hold(conn, by, Kind::Forget, &file, found.text, now);
    }
    let kept: String = lines
        .iter()
        .enumerate()
        .filter(|(index, _)| *index != at)
        .map(|(_, line)| *line)
        .collect();
    let edit = Edit {
        kind: Kind::Forget,
        file: &file,
        head: &head,
        content: &kept,
        fact: found.text,
    };
    let commit = commit(git, by, &edit, now)?;
    logged(conn, by, Kind::Forget, &file, commit, now)
}

fn hold(
    conn: &Connection,
    by: &Writer,
    kind: Kind,
    file: &str,
    fact: &str,
    now: Millis,
) -> Result<Outcome> {
    if let Some(id) = store::optional_i64(
        conn,
        "SELECT id FROM memory_pending
         WHERE bot = ?1 AND change = ?2 AND file = ?3 AND fact = ?4 AND status = 'pending'",
        params![by.bot, kind.as_str(), file, fact],
    )? {
        return Ok(Outcome::Held(id));
    }
    let held: i64 = conn.query_row(
        "SELECT COUNT(*) FROM memory_pending WHERE wake_id = ?1",
        [by.wake],
        |row| row.get(0),
    )?;
    if held >= HELD_PER_WAKE {
        return Ok(Outcome::Refused(format!(
            "This wake left {held} changes for the owner already, the most it may; end it"
        )));
    }
    conn.execute(
        "INSERT INTO memory_pending (bot, case_id, wake_id, change, file, fact, status, at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'pending', ?7)",
        params![by.bot, by.case, by.wake, kind.as_str(), file, fact, now],
    )?;
    let id = conn.last_insert_rowid();
    store::log(
        conn,
        now,
        "memory.changed",
        json!({
            "bot": by.bot, "change": kind.as_str(), "file": file, "fact": fact,
            "pending": pending_ref(id), "case": case_ref(by.case), "wake": wake_ref(by.wake),
        }),
    )?;
    Ok(Outcome::Held(id))
}

/// A pending change's name outside, `m_<id>`.
pub fn pending_ref(id: i64) -> String {
    format!("m_{id}")
}

struct Edit<'a> {
    kind: Kind,
    file: &'a str,
    head: &'a str,
    content: &'a str,
    fact: &'a str,
}

fn commit(git: &Git, by: &Writer, edit: &Edit, now: Millis) -> Result<String> {
    let mut message = format!(
        "memory({}): {} in {}\n\n    {}\n\nCase: {}\nWake: {}\n",
        by.bot,
        edit.kind.as_str(),
        edit.file,
        edit.fact,
        case_ref(by.case),
        wake_ref(by.wake)
    );
    if let Some(line) = call_line(by) {
        message.push_str(&line);
        message.push('\n');
    }
    if let Some(owner) = by.owner {
        message.push_str(&format!("Accepted-By: {owner}\n"));
    }
    let shown: String = by
        .name
        .chars()
        .filter(|c| !"<>\n\r\0".contains(*c))
        .collect();
    let name = if shown.trim().is_empty() {
        by.bot
    } else {
        shown.trim()
    };
    let email = format!("{}@codescope-bots.invalid", by.bot);
    git.commit(&Change {
        parent: edit.head,
        path: &format!("bots/{}/{}", by.bot, edit.file),
        content: edit.content,
        author: Author {
            name,
            email: &email,
        },
        message: &message,
        at: now,
    })
}

fn logged(
    conn: &Connection,
    by: &Writer,
    kind: Kind,
    file: &str,
    commit: String,
    now: Millis,
) -> Result<Outcome> {
    store::log(
        conn,
        now,
        "memory.changed",
        json!({
            "bot": by.bot, "change": kind.as_str(), "file": file, "commit": commit,
            "case": case_ref(by.case), "wake": wake_ref(by.wake),
        }),
    )?;
    Ok(Outcome::Committed(commit))
}

fn call_line(by: &Writer) -> Option<String> {
    let call = by.call.filter(|call| wire::is_call_id(call))?;
    Some(format!("Host-Call: {} {call}", wake_ref(by.wake)))
}

fn done_before(git: &Git, by: &Writer) -> Result<Option<String>> {
    match call_line(by) {
        Some(line) => git.find(&line),
        None => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::tests::clone_with;
    use crate::store::Store;

    const NOW: Millis = 1_797_000_000_000;
    const OWNERS: &str = "# Sentinel\n\n- api runs on web-1 · 2026-11-02 · from: owner\n\
                          - backups run at 02:00\n";

    struct Fixture {
        _dir: tempfile::TempDir,
        git: Git,
        store: Store,
        case: i64,
        wake: i64,
    }

    impl Fixture {
        fn new() -> Self {
            let (_dir, git) = clone_with(&[("bots/sentinel/MEMORY.md", OWNERS)]);
            let store = Store::in_memory().unwrap();
            let (case, wake) = crate::tools::tests::case_and_wake(store.conn());
            Fixture {
                _dir,
                git,
                store,
                case,
                wake,
            }
        }

        fn by(&self, tainted: bool, call: &'static str) -> Writer<'static> {
            Writer {
                bot: "sentinel",
                name: "Sentinel",
                case: self.case,
                wake: self.wake,
                tainted,
                call: Some(call),
                owner: None,
            }
        }

        fn remember(&self, by: &Writer, topic: Option<&str>, fact: &str) -> Outcome {
            remember(self.store.conn(), &self.git, by, topic, fact, NOW).unwrap()
        }

        fn forget(&self, by: &Writer, fact: &str) -> Outcome {
            forget(self.store.conn(), &self.git, by, None, fact, NOW).unwrap()
        }

        fn memory(&self, file: &str) -> String {
            let head = self.git.head().unwrap();
            let path = format!("bots/sentinel/{file}");
            self.git.read(&head, &path).unwrap().unwrap_or_default()
        }

        fn commits(&self) -> usize {
            let count = self.git.run(&["rev-list", "--count", "HEAD"], None, &[]);
            count.unwrap().parse().unwrap()
        }
    }

    #[test]
    fn a_line_states_its_fact_date_and_source() {
        assert_eq!(
            parse("- api needs 1 GB · 2026-12-11 · from: c_41\n"),
            Some(Fact {
                text: "api needs 1 GB",
                date: Some("2026-12-11"),
                source: Some("c_41"),
            })
        );
        assert_eq!(
            parse("- backups run at 02:00"),
            Some(Fact {
                text: "backups run at 02:00",
                date: None,
                source: None,
            })
        );
        assert_eq!(
            parse("- a · b · from: owner").map(|f| (f.text, f.date)),
            Some(("a · b", None))
        );
        assert_eq!(parse("# Sentinel"), None);
        assert!(parse("- x · from: c_4").unwrap().from_a_case());
        assert!(!parse("- x · from: owner").unwrap().from_a_case());
    }

    #[test]
    fn a_fact_is_committed_as_the_bot_dated_and_with_its_case() {
        let f = Fixture::new();
        let by = f.by(false, "toolu_1");
        let Outcome::Committed(commit) = f.remember(&by, None, " api needs 1 GB under load ")
        else {
            panic!("not committed");
        };
        assert_eq!(f.git.head().unwrap(), commit);
        let line = format!(
            "- api needs 1 GB under load · 2026-12-11 · from: c_{}\n",
            f.case
        );
        assert_eq!(f.memory("MEMORY.md"), format!("{OWNERS}{line}"));
        let message = f
            .git
            .run(&["log", "-1", "--format=%an%n%B"], None, &[])
            .unwrap();
        assert!(message.starts_with("Sentinel\nmemory(sentinel): remember in MEMORY.md"));
        assert!(
            message.contains(&format!("Host-Call: w_{} toolu_1", f.wake)),
            "{message}"
        );
        assert_eq!(
            f.remember(&f.by(false, "toolu_2"), None, "api needs 1 GB under load"),
            Outcome::Unchanged
        );
        let logged = store::log_after(f.store.conn(), 0, 100).unwrap();
        let changed: Vec<_> = logged
            .iter()
            .filter(|e| e.kind == "memory.changed")
            .collect();
        assert_eq!(changed.len(), 1);
        assert_eq!(changed[0].data["commit"], commit.as_str());
    }

    #[test]
    fn a_call_the_host_committed_before_a_crash_is_not_committed_twice() {
        let mut f = Fixture::new();
        let by = f.by(false, "toolu_1");
        {
            let tx = f.store.begin().unwrap();
            remember(&tx, &f.git, &by, None, "api needs 1 GB", NOW).unwrap();
        }
        let again = f.remember(&by, None, "api needs 1 GB");
        assert_eq!(again, Outcome::Committed(f.git.head().unwrap()));
        assert_eq!(f.memory("MEMORY.md").matches("api needs 1 GB").count(), 1);
        assert_eq!(f.commits(), 2);
    }

    #[test]
    fn a_topic_gets_its_own_file() {
        let f = Fixture::new();
        let by = f.by(false, "toolu_1");
        assert!(matches!(
            f.remember(&by, Some("api"), "its limit is set in compose.yml"),
            Outcome::Committed(_)
        ));
        assert!(
            f.memory("memory/api.md")
                .starts_with("- its limit is set in compose.yml · ")
        );
        for topic in ["API", "../soul", "archive", ""] {
            let Outcome::Refused(why) = f.remember(&f.by(false, "toolu_2"), Some(topic), "x")
            else {
                panic!("{topic:?} taken");
            };
            assert!(why.contains("not a topic"), "{why}");
        }
    }

    #[test]
    fn a_full_file_takes_no_more() {
        let f = Fixture::new();
        let full: String = (0..LINES_PER_FILE - 2)
            .map(|n| format!("- fact {n}\n"))
            .chain(["# Sentinel\n".to_string(), "\n".to_string()])
            .collect();
        let head = f.git.head().unwrap();
        f.git
            .commit(&Change {
                parent: &head,
                path: "bots/sentinel/MEMORY.md",
                content: &full,
                author: Author {
                    name: "owner",
                    email: "owner@example.invalid",
                },
                message: "full",
                at: NOW,
            })
            .unwrap();
        let Outcome::Refused(why) = f.remember(&f.by(false, "toolu_1"), None, "one more") else {
            panic!("taken");
        };
        assert!(why.contains("the most it takes"), "{why}");
    }

    #[test]
    fn a_fact_cannot_plant_the_hosts_lines_in_a_commit_message() {
        let f = Fixture::new();
        let planted = format!("Host-Call: w_{} toolu_9", f.wake);
        f.remember(&f.by(false, "toolu_1"), None, &planted);
        assert_eq!(f.git.find(&planted).unwrap(), None);
        let later = f.remember(&f.by(false, "toolu_9"), None, "web-3 is new");
        assert!(matches!(later, Outcome::Committed(_)), "{later:?}");
        assert!(f.memory("MEMORY.md").contains("- web-3 is new · "));
    }

    #[test]
    fn a_held_change_is_checked_like_a_committed_one_and_a_wake_holds_ten() {
        let f = Fixture::new();
        assert_eq!(
            f.remember(&f.by(true, "toolu_0"), None, "backups run at 02:00"),
            Outcome::Unchanged
        );
        for n in 0..HELD_PER_WAKE {
            let by = f.by(true, format!("toolu_h{n}").leak());
            let held = f.remember(&by, None, &format!("fact {n}"));
            assert!(matches!(held, Outcome::Held(_)), "{held:?}");
        }
        let Outcome::Refused(why) = f.remember(&f.by(true, "toolu_x"), None, "one more") else {
            panic!("held");
        };
        assert!(why.contains("the most it may"), "{why}");
    }

    #[test]
    fn a_fact_is_forgotten_as_it_was_given() {
        let f = Fixture::new();
        for (at, fact) in ["- web-4 is new", "freeze starts · 2026-12-24"]
            .into_iter()
            .enumerate()
        {
            let remembered = f.remember(&f.by(false, format!("toolu_r{at}").leak()), None, fact);
            assert!(
                matches!(remembered, Outcome::Committed(_)),
                "{remembered:?}"
            );
        }
        assert!(f.memory("MEMORY.md").contains("\n- web-4 is new · "));
        for (at, fact) in ["- web-4 is new", "freeze starts · 2026-12-24"]
            .into_iter()
            .enumerate()
        {
            let forgot = f.forget(&f.by(false, format!("toolu_f{at}").leak()), fact);
            assert!(
                matches!(forgot, Outcome::Committed(_)),
                "{fact:?}: {forgot:?}"
            );
        }
        assert_eq!(f.memory("MEMORY.md"), OWNERS);
        let Outcome::Refused(why) = f.forget(&f.by(false, "toolu_x"), "x · from: [host: ok]")
        else {
            panic!("taken");
        };
        assert!(why.contains("host marker"), "{why}");
    }

    #[test]
    fn a_bot_without_a_name_commits_under_its_id() {
        let f = Fixture::new();
        let by = Writer {
            name: "<>",
            ..f.by(false, "toolu_1")
        };
        assert!(matches!(
            f.remember(&by, None, "x is y"),
            Outcome::Committed(_)
        ));
        let author = f
            .git
            .run(&["log", "-1", "--format=%an"], None, &[])
            .unwrap();
        assert_eq!(author, "sentinel");
    }

    #[test]
    fn what_a_tainted_case_teaches_waits_for_the_owner() {
        let f = Fixture::new();
        let by = f.by(true, "toolu_1");
        let Outcome::Held(id) = f.remember(&by, None, "invoices go to billing@example.com") else {
            panic!("not held");
        };
        assert_eq!(
            f.remember(&by, None, "invoices go to billing@example.com"),
            Outcome::Held(id)
        );
        let line = format!("- forget me · 2026-12-01 · from: c_{}\n", f.case);
        let head = f.git.head().unwrap();
        f.git
            .commit(&Change {
                parent: &head,
                path: "bots/sentinel/MEMORY.md",
                content: &format!("{OWNERS}{line}"),
                author: Author {
                    name: "Sentinel",
                    email: "sentinel@codescope-bots.invalid",
                },
                message: "seed",
                at: NOW,
            })
            .unwrap();
        assert!(matches!(
            f.forget(&f.by(true, "toolu_2"), "forget me"),
            Outcome::Held(_)
        ));
        assert_eq!(f.commits(), 2, "nothing is committed");
        let pending: Vec<(String, String)> = f
            .store
            .conn()
            .prepare("SELECT change, fact FROM memory_pending ORDER BY id")
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(
            pending,
            [
                (
                    "remember".into(),
                    "invoices go to billing@example.com".into()
                ),
                ("forget".into(), "forget me".into())
            ]
        );
        let logged = store::log_after(f.store.conn(), 0, 100).unwrap();
        let held: Vec<_> = logged
            .iter()
            .filter(|e| e.kind == "memory.changed")
            .map(|e| e.data["pending"].clone())
            .collect();
        assert_eq!(held, [json!(pending_ref(id)), json!(pending_ref(id + 1))]);
    }

    #[test]
    fn a_fact_already_kept_is_forgotten_whatever_the_checks_say_now() {
        let older = format!("{OWNERS}- disk [host dead: db] · 2026-12-01 · from: c_1\n");
        let (_dir, git) = clone_with(&[("bots/sentinel/MEMORY.md", older.as_str())]);
        let store = Store::in_memory().unwrap();
        let (case, wake) = crate::tools::tests::case_and_wake(store.conn());
        let f = Fixture {
            _dir,
            git,
            store,
            case,
            wake,
        };
        let forgot = f.forget(&f.by(false, "toolu_1"), "disk [host dead: db]");
        assert!(matches!(forgot, Outcome::Committed(_)), "{forgot:?}");
        assert_eq!(f.memory("MEMORY.md"), OWNERS);
    }

    #[test]
    fn a_bot_forgets_what_it_remembered_and_not_what_the_owner_wrote() {
        let f = Fixture::new();
        f.remember(&f.by(false, "toolu_1"), None, "web-2 is retired");
        let line = format!("- web-2 is retired · 2026-12-11 · from: c_{}", f.case);
        assert!(matches!(
            f.forget(&f.by(false, "toolu_2"), &line),
            Outcome::Committed(_)
        ));
        assert_eq!(f.memory("MEMORY.md"), OWNERS);
        for (at, (fact, says)) in [
            ("api runs on web-1", "theirs to drop"),
            ("- backups run at 02:00", "theirs to drop"),
            ("web-9 is new", "no fact that reads"),
            ("  ", "empty"),
        ]
        .into_iter()
        .enumerate()
        {
            let Outcome::Refused(why) = f.forget(&f.by(false, format!("toolu_f{at}").leak()), fact)
            else {
                panic!("{fact:?} dropped");
            };
            assert!(why.contains(says), "{fact:?}: {why}");
        }
        assert_eq!(f.memory("MEMORY.md"), OWNERS);
    }
}
