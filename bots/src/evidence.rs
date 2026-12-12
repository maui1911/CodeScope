//! Evidence: what a bot's read commands returned, put on its case when the bot cites them in a
//! reply. The host takes the command from its own hook decision and the output from the agent's
//! stream, so the bot's word adds neither. See `docs/bots/host-api.md` §5 and
//! `docs/bots/agent-backends.md` §2.5.
//!
//! A read is recorded when the hook lets it run, and its output when the stream returns it. A
//! cite may come before the output: the evidence then goes on the case once the output is in.

use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::json;

use crate::cases;
use crate::reads;
use crate::store::wake_ref;
use crate::time::{Millis, rfc3339};
use crate::written;

/// The most characters of a read's output the host keeps; the rest is cut.
pub const OUTPUT_MAX: usize = 16_000;

/// The most reads one reply cites.
pub const CITES_MAX: usize = 10;

/// `command` as the host shows it, its words with one space between, and as it matches cites
/// on: its words as a JSON array, so `'a b' c` and `a 'b c'` stay apart. `None` when it is not
/// one command.
pub fn spelled(command: &str) -> Option<(String, String)> {
    let words = reads::split(command).ok()?;
    if words.is_empty() {
        return None;
    }
    Some((words.join(" "), serde_json::to_string(&words).ok()?))
}

/// `output` with each line shaped like a secret (a key, a token, a password written as a
/// setting) replaced by a line saying what it held, as `security.md` §6 asks of command output
/// before it reaches a case. The host's own secrets are replaced before this.
pub fn without_secret_shapes(output: &str) -> String {
    output
        .split_inclusive('\n')
        .map(|line| match written::secret_shape(line) {
            Some(kind) => {
                let end = if line.ends_with('\n') { "\n" } else { "" };
                format!("[a line with {kind}, held back]{end}")
            }
            None => line.to_string(),
        })
        .collect()
}

/// Records that the hook let `command`, read template `read`, run as call `call` of `wake` on
/// `case`. A call recorded before stays as it was.
pub fn ran(
    conn: &Connection,
    wake: i64,
    case: i64,
    call: &str,
    read: &str,
    command: &str,
    now: Millis,
) -> Result<()> {
    let Some((command, argv)) = spelled(command) else {
        return Ok(());
    };
    conn.execute(
        "INSERT OR IGNORE INTO reads (wake_id, case_id, call_id, read, command, argv, ran_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![wake, case, call, read, command, argv, now],
    )?;
    Ok(())
}

/// Forgets call `call` of `wake` as a read, unless it is on its case already: the hook never
/// got the host's allow, so the call did not run.
pub fn unran(conn: &Connection, wake: i64, call: &str) -> Result<()> {
    conn.execute(
        "DELETE FROM reads WHERE wake_id = ?1 AND call_id = ?2 AND evidence IS NULL",
        params![wake, call],
    )?;
    Ok(())
}

/// Keeps what call `call` of `wake` returned, cut to [`OUTPUT_MAX`]; `output` is already
/// redacted. A call that is no recorded read, or whose output is in, changes nothing. A read
/// cited already goes on its case now.
pub fn returned(
    conn: &Connection,
    wake: i64,
    call: &str,
    output: &str,
    failed: bool,
    now: Millis,
) -> Result<()> {
    let clipped = output.chars().count() > OUTPUT_MAX;
    let kept = if clipped {
        reads::clip(output, OUTPUT_MAX)
    } else {
        output.to_string()
    };
    let changed = conn.execute(
        "UPDATE reads SET output = ?3, clipped = ?4, failed = ?5
         WHERE wake_id = ?1 AND call_id = ?2 AND output IS NULL",
        params![wake, call, kept, clipped, failed],
    )?;
    if changed == 0 {
        return Ok(());
    }
    let row: Option<(i64, bool)> = conn
        .query_row(
            "SELECT id, cited_at IS NOT NULL FROM reads WHERE wake_id = ?1 AND call_id = ?2",
            params![wake, call],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    if let Some((id, true)) = row {
        put(conn, id, now)?;
    }
    Ok(())
}

/// The reads of `case` that `commands` name, the newest run of each; `Err` names the first
/// command that is no read made on the case.
pub fn find(
    conn: &Connection,
    case: i64,
    commands: &[String],
) -> Result<std::result::Result<Vec<i64>, String>> {
    let mut found = Vec::new();
    for command in commands {
        let Some((_, argv)) = spelled(command) else {
            return Ok(Err(command.clone()));
        };
        let id: Option<i64> = conn
            .query_row(
                "SELECT id FROM reads WHERE case_id = ?1 AND argv = ?2
                 ORDER BY id DESC LIMIT 1",
                params![case, argv],
                |row| row.get(0),
            )
            .optional()?;
        match id {
            Some(id) if !found.contains(&id) => found.push(id),
            Some(_) => {}
            None => return Ok(Err(command.clone())),
        }
    }
    Ok(Ok(found))
}

/// Cites the reads `ids`: each whose output is in goes on its case, once; the others when their
/// output comes in.
pub fn cite(conn: &Connection, ids: &[i64], now: Millis) -> Result<()> {
    for &id in ids {
        conn.execute(
            "UPDATE reads SET cited_at = ?2 WHERE id = ?1 AND cited_at IS NULL",
            params![id, now],
        )?;
        let ready: bool = conn.query_row(
            "SELECT output IS NOT NULL FROM reads WHERE id = ?1",
            [id],
            |row| row.get(0),
        )?;
        if ready {
            put(conn, id, now)?;
        }
    }
    Ok(())
}

/// How many reads `wake` made.
pub fn made(conn: &Connection, wake: i64) -> Result<i64> {
    Ok(conn.query_row(
        "SELECT COUNT(*) FROM reads WHERE wake_id = ?1",
        [wake],
        |row| row.get(0),
    )?)
}

/// Puts read `id` on its case as evidence, unless it is there already.
fn put(conn: &Connection, id: i64, now: Millis) -> Result<()> {
    type Row = (i64, i64, String, String, i64, Option<String>, bool, bool, Option<i64>);
    let (wake, case, read, command, ran_at, output, clipped, failed, evidence): Row = conn
        .query_row(
            "SELECT wake_id, case_id, read, command, ran_at, output, clipped, failed, evidence
             FROM reads WHERE id = ?1",
            [id],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                    row.get(7)?,
                    row.get(8)?,
                ))
            },
        )?;
    if evidence.is_some() {
        return Ok(());
    }
    let entry = cases::timeline(
        conn,
        case,
        "evidence",
        json!({ "read": read, "command": command, "ran_at": rfc3339(ran_at),
                "output": output.unwrap_or_default(), "clipped": clipped, "failed": failed,
                "wake": wake_ref(wake) }),
        now,
    )?;
    conn.execute(
        "UPDATE reads SET evidence = ?2 WHERE id = ?1",
        params![id, entry],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use super::*;
    use crate::store::Store;
    use crate::tools::tests::case_and_wake;

    fn evidence(conn: &Connection, case: i64) -> Vec<Value> {
        let mut statement = conn
            .prepare("SELECT data FROM timeline WHERE case_id = ?1 AND kind = 'evidence'")
            .unwrap();
        statement
            .query_map([case], |row| row.get::<_, String>(0))
            .unwrap()
            .map(|data| serde_json::from_str(&data.unwrap()).unwrap())
            .collect()
    }

    #[test]
    fn a_cited_read_goes_on_the_case_once_with_what_the_stream_returned() {
        let store = Store::in_memory().unwrap();
        let conn = store.conn();
        let (case, wake) = case_and_wake(conn);
        ran(conn, wake, case, "toolu_1", "docker-ps", "docker  ps   -a", 2_000).unwrap();
        returned(conn, wake, "toolu_1", "api  Restarting (137)", false, 2_500).unwrap();
        let ids = find(conn, case, &["docker ps -a".into()]).unwrap().unwrap();
        cite(conn, &ids, 3_000).unwrap();
        cite(conn, &ids, 3_100).unwrap();
        let put = evidence(conn, case);
        assert_eq!(put.len(), 1);
        assert_eq!(put[0]["read"], "docker-ps");
        assert_eq!(put[0]["command"], "docker ps -a");
        assert_eq!(put[0]["output"], "api  Restarting (137)");
        assert_eq!(put[0]["failed"], false);
        assert_eq!(put[0]["wake"], wake_ref(wake));
    }

    #[test]
    fn a_read_cited_before_its_output_came_in_goes_on_the_case_when_it_does() {
        let store = Store::in_memory().unwrap();
        let conn = store.conn();
        let (case, wake) = case_and_wake(conn);
        ran(conn, wake, case, "toolu_1", "free", "free -m", 2_000).unwrap();
        let ids = find(conn, case, &["free -m".into()]).unwrap().unwrap();
        cite(conn, &ids, 2_100).unwrap();
        assert!(evidence(conn, case).is_empty());
        returned(conn, wake, "toolu_1", "Mem: 512", false, 2_200).unwrap();
        returned(conn, wake, "toolu_1", "a second answer to the same call", false, 2_300).unwrap();
        let put = evidence(conn, case);
        assert_eq!(put.len(), 1);
        assert_eq!(put[0]["output"], "Mem: 512");
    }

    #[test]
    fn an_uncited_read_stays_off_the_case_and_a_cite_names_only_reads_of_the_case() {
        let store = Store::in_memory().unwrap();
        let conn = store.conn();
        let (case, wake) = case_and_wake(conn);
        ran(conn, wake, case, "toolu_1", "df", "df -h", 2_000).unwrap();
        returned(conn, wake, "toolu_1", "/ 91%", false, 2_100).unwrap();
        assert!(evidence(conn, case).is_empty());
        assert_eq!(made(conn, wake).unwrap(), 1);
        let unknown = find(conn, case, &["df -h".into(), "cat /etc/shadow".into()]).unwrap();
        assert_eq!(unknown, Err("cat /etc/shadow".to_string()));
        assert_eq!(find(conn, case + 1, &["df -h".into()]).unwrap(), Err("df -h".into()));
        // An answer for a call that is no read, such as a host tool's, is not kept.
        returned(conn, wake, "toolu_9", "Sent to the owner.", false, 2_200).unwrap();
        assert_eq!(made(conn, wake).unwrap(), 1);
    }

    #[test]
    fn a_line_shaped_like_a_secret_is_held_back_and_the_rest_kept() {
        let output = "DB_HOST=db-1\npassword = hunter2hunter2\nuptime 3 days";
        let kept = without_secret_shapes(output);
        assert!(kept.starts_with("DB_HOST=db-1\n[a line with "), "{kept}");
        assert!(kept.ends_with(", held back]\nuptime 3 days"), "{kept}");
        assert!(!kept.contains("hunter2"));
        assert_eq!(without_secret_shapes("Mem: 512\n"), "Mem: 512\n");
    }

    #[test]
    fn a_cite_matches_the_words_of_a_command_not_its_text() {
        let store = Store::in_memory().unwrap();
        let conn = store.conn();
        let (case, wake) = case_and_wake(conn);
        ran(conn, wake, case, "toolu_1", "search", "rg -n 'foo bar' /work/log", 2_000).unwrap();
        let other = find(conn, case, &["rg -n foo 'bar /work/log'".into()]).unwrap();
        assert!(other.is_err());
        let same = find(conn, case, &["rg  -n \"foo bar\" /work/log".into()]).unwrap();
        assert_eq!(same.map(|ids| ids.len()), Ok(1));
    }

    #[test]
    fn a_read_whose_allow_never_reached_the_hook_is_forgotten() {
        let store = Store::in_memory().unwrap();
        let conn = store.conn();
        let (case, wake) = case_and_wake(conn);
        ran(conn, wake, case, "toolu_1", "free", "free -m", 2_000).unwrap();
        unran(conn, wake, "toolu_1").unwrap();
        // Claude Code still returns the refusal for the call; it is no read's output.
        returned(conn, wake, "toolu_1", "The host decided too late", true, 2_100).unwrap();
        assert_eq!(made(conn, wake).unwrap(), 0);
        assert!(find(conn, case, &["free -m".into()]).unwrap().is_err());
    }

    #[test]
    fn a_long_output_is_cut_and_says_so_and_a_failed_read_says_that() {
        let store = Store::in_memory().unwrap();
        let conn = store.conn();
        let (case, wake) = case_and_wake(conn);
        ran(conn, wake, case, "toolu_1", "docker-logs", "docker logs api", 2_000).unwrap();
        returned(conn, wake, "toolu_1", &"x".repeat(OUTPUT_MAX + 5), true, 2_100).unwrap();
        let ids = find(conn, case, &["docker logs api".into()]).unwrap().unwrap();
        cite(conn, &ids, 2_200).unwrap();
        let put = evidence(conn, case);
        assert_eq!(put[0]["clipped"], true);
        assert_eq!(put[0]["failed"], true);
        assert_eq!(put[0]["output"].as_str().unwrap().chars().count(), OUTPUT_MAX + 1);
    }
}
