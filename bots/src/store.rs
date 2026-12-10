//! The host's database: SQLite in WAL mode. See `docs/bots/host-api.md` §6.

use std::path::Path;

use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde_json::Value;

use crate::time::Millis;

const MIGRATIONS: &[&str] = &[
    r#"
CREATE TABLE log (
    seq  INTEGER PRIMARY KEY AUTOINCREMENT,
    at   INTEGER NOT NULL,
    type TEXT NOT NULL,
    data TEXT NOT NULL
);
CREATE TABLE events (
    id          INTEGER PRIMARY KEY,
    connector   TEXT NOT NULL,
    external_id TEXT NOT NULL,
    kind        TEXT NOT NULL,
    subject     TEXT NOT NULL,
    origin      TEXT NOT NULL,
    actor       TEXT,
    to_bot      TEXT,
    occurred_at TEXT NOT NULL,
    received_at INTEGER NOT NULL,
    title       TEXT NOT NULL,
    body        TEXT NOT NULL,
    data        TEXT NOT NULL,
    UNIQUE (connector, external_id)
);
CREATE TABLE cases (
    id          INTEGER PRIMARY KEY,
    bot         TEXT NOT NULL,
    kind        TEXT NOT NULL,
    title       TEXT NOT NULL,
    status      TEXT NOT NULL,
    priority    TEXT NOT NULL,
    tainted     INTEGER NOT NULL DEFAULT 0,
    summary     TEXT NOT NULL DEFAULT '',
    follows     INTEGER REFERENCES cases (id),
    opened_at   INTEGER NOT NULL,
    updated_at  INTEGER NOT NULL,
    resolved_at INTEGER
);
CREATE TABLE case_subjects (
    case_id INTEGER NOT NULL REFERENCES cases (id),
    subject TEXT NOT NULL,
    since   INTEGER NOT NULL,
    until   INTEGER
);
CREATE INDEX case_subjects_by_subject ON case_subjects (subject);
CREATE TABLE timeline (
    id      INTEGER PRIMARY KEY,
    case_id INTEGER NOT NULL REFERENCES cases (id),
    at      INTEGER NOT NULL,
    kind    TEXT NOT NULL,
    data    TEXT NOT NULL
);
CREATE INDEX timeline_by_case ON timeline (case_id, id);
CREATE TABLE wakes (
    id          INTEGER PRIMARY KEY,
    case_id     INTEGER NOT NULL REFERENCES cases (id),
    bot         TEXT NOT NULL,
    priority    TEXT NOT NULL,
    status      TEXT NOT NULL,
    attempts    INTEGER NOT NULL DEFAULT 0,
    failures    INTEGER NOT NULL DEFAULT 0,
    queued_at   INTEGER NOT NULL,
    started_at  INTEGER,
    finished_at INTEGER,
    outcome     TEXT
);
CREATE INDEX wakes_by_status ON wakes (status);
CREATE TABLE case_events (
    case_id  INTEGER NOT NULL REFERENCES cases (id),
    bot      TEXT NOT NULL,
    event_id INTEGER NOT NULL REFERENCES events (id),
    priority TEXT NOT NULL,
    wake_id  INTEGER REFERENCES wakes (id),
    PRIMARY KEY (case_id, bot, event_id)
);
CREATE TABLE sessions (
    case_id    INTEGER NOT NULL REFERENCES cases (id),
    bot        TEXT NOT NULL,
    backend    TEXT NOT NULL,
    session_id TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    PRIMARY KEY (case_id, bot, backend)
);
CREATE TABLE asks (
    id         INTEGER PRIMARY KEY,
    case_id    INTEGER NOT NULL REFERENCES cases (id),
    asker      TEXT NOT NULL,
    purpose    TEXT,
    wake_id    INTEGER REFERENCES wakes (id),
    question   TEXT NOT NULL,
    options    TEXT NOT NULL,
    status     TEXT NOT NULL,
    answer     TEXT,
    opened_at  INTEGER NOT NULL,
    expires_at INTEGER,
    on_expiry  TEXT,
    closed_at  INTEGER
);
CREATE INDEX asks_by_status ON asks (status);
CREATE TABLE bot_state (
    bot    TEXT PRIMARY KEY,
    paused INTEGER NOT NULL,
    since  INTEGER NOT NULL
);
"#,
    r#"
CREATE TABLE host_meta (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
CREATE TABLE pairing_codes (
    code_hash  TEXT PRIMARY KEY,
    device     TEXT,
    scopes     TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL,
    used_at    INTEGER,
    burned_at  INTEGER
);
CREATE TABLE devices (
    id           TEXT PRIMARY KEY,
    name         TEXT NOT NULL,
    platform     TEXT NOT NULL,
    app_version  TEXT NOT NULL,
    scopes       TEXT NOT NULL,
    token_hash   TEXT NOT NULL UNIQUE,
    paired_at    INTEGER NOT NULL,
    last_used_at INTEGER,
    revoked_at   INTEGER
);
"#,
];

/// The host's open database.
pub struct Store {
    conn: Connection,
}

impl Store {
    /// Opens or creates the database at `path`, in WAL mode, and brings its schema up to date.
    pub fn open(path: &Path) -> Result<Self> {
        let conn = Connection::open(path).with_context(|| format!("opening {}", path.display()))?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "FULL")?;
        Self::ready(conn)
    }

    /// A database in memory, for tests.
    pub fn in_memory() -> Result<Self> {
        Self::ready(Connection::open_in_memory()?)
    }

    fn ready(mut conn: Connection) -> Result<Self> {
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        migrate(&mut conn)?;
        Ok(Store { conn })
    }

    /// Starts a transaction; everything one change does is written in one.
    pub fn begin(&mut self) -> Result<Transaction<'_>> {
        Ok(self.conn.transaction()?)
    }

    /// The connection, for reads.
    pub fn conn(&self) -> &Connection {
        &self.conn
    }
}

fn migrate(conn: &mut Connection) -> Result<()> {
    let version: i64 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
    let version = usize::try_from(version).unwrap_or(usize::MAX);
    if version > MIGRATIONS.len() {
        anyhow::bail!(
            "the database is at schema {version}, newer than this host knows ({}); \
             run the newer host",
            MIGRATIONS.len()
        );
    }
    for (index, sql) in MIGRATIONS.iter().enumerate().skip(version) {
        let tx = conn.transaction()?;
        tx.execute_batch(sql)?;
        tx.pragma_update(None, "user_version", index as i64 + 1)?;
        tx.commit()?;
    }
    Ok(())
}

/// Appends a change to the log that the stream and the audit read; returns its `seq`.
pub fn log(conn: &Connection, at: Millis, kind: &str, data: Value) -> Result<i64> {
    conn.execute(
        "INSERT INTO log (at, type, data) VALUES (?1, ?2, ?3)",
        params![at, kind, data.to_string()],
    )?;
    Ok(conn.last_insert_rowid())
}

/// One row of the log.
#[derive(Debug, Clone, PartialEq)]
pub struct LogEntry {
    /// Its position; strictly increasing.
    pub seq: i64,
    /// When it was written.
    pub at: Millis,
    /// `case.opened`, `wake.queued`, …
    pub kind: String,
    /// The change's detail.
    pub data: Value,
}

/// The last `seq` written; 0 for an empty log.
pub fn last_seq(conn: &Connection) -> Result<i64> {
    Ok(
        conn.query_row("SELECT COALESCE(MAX(seq), 0) FROM log", [], |row| {
            row.get(0)
        })?,
    )
}

/// The log after `seq`, oldest first, at most `limit` rows.
pub fn log_after(conn: &Connection, seq: i64, limit: usize) -> Result<Vec<LogEntry>> {
    let mut stmt =
        conn.prepare("SELECT seq, at, type, data FROM log WHERE seq > ?1 ORDER BY seq LIMIT ?2")?;
    let rows = stmt.query_map(params![seq, limit as i64], |row| {
        let data: String = row.get(3)?;
        Ok(LogEntry {
            seq: row.get(0)?,
            at: row.get(1)?,
            kind: row.get(2)?,
            data: serde_json::from_str(&data).unwrap_or(Value::Null),
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// The name a case has outside the database: `c_41`.
pub fn case_ref(id: i64) -> String {
    format!("c_{id}")
}

/// The name an ask has outside the database: `a_77`.
pub fn ask_ref(id: i64) -> String {
    format!("a_{id}")
}

/// The name a wake has outside the database: `w_9`.
pub fn wake_ref(id: i64) -> String {
    format!("w_{id}")
}

/// Reads a `c_41`-style name back to its row id.
pub fn parse_ref(prefix: &str, text: &str) -> Option<i64> {
    let digits = text.strip_prefix(prefix)?.strip_prefix('_')?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

/// Reads a name the host stored, such as a priority; refuses one this host does not know
/// rather than guessing, since only a newer host can have written it.
pub(crate) fn decode<T>(text: &str, parse: impl Fn(&str) -> Option<T>, what: &str) -> Result<T> {
    parse(text).ok_or_else(|| {
        anyhow::anyhow!("the database holds the {what} {text:?}, which this host does not know")
    })
}

/// Runs `sql` with `params` and returns the first column of its first row, if any.
pub(crate) fn optional_i64(
    conn: &Connection,
    sql: &str,
    params: impl rusqlite::Params,
) -> Result<Option<i64>> {
    Ok(conn.query_row(sql, params, |row| row.get(0)).optional()?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_new_database_gets_the_whole_schema() {
        let store = Store::in_memory().unwrap();
        let version: i64 = store
            .conn()
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap();
        assert_eq!(version, MIGRATIONS.len() as i64);
    }

    #[test]
    fn a_file_database_reopens_without_migrating_again() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("host.db");
        {
            let mut store = Store::open(&path).unwrap();
            let tx = store.begin().unwrap();
            log(&tx, 1, "test", json!({})).unwrap();
            tx.commit().unwrap();
        }
        let store = Store::open(&path).unwrap();
        assert_eq!(log_after(store.conn(), 0, 10).unwrap().len(), 1);
        let mode: String = store
            .conn()
            .pragma_query_value(None, "journal_mode", |r| r.get(0))
            .unwrap();
        assert_eq!(mode, "wal");
    }

    #[test]
    fn a_newer_schema_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("host.db");
        {
            let conn = Connection::open(&path).unwrap();
            conn.pragma_update(None, "user_version", 99).unwrap();
        }
        let error = Store::open(&path).err().unwrap();
        assert!(error.to_string().contains("newer"), "{error}");
    }

    #[test]
    fn the_log_reads_back_in_order_after_a_cursor() {
        let mut store = Store::in_memory().unwrap();
        let tx = store.begin().unwrap();
        let first = log(&tx, 10, "a", json!({ "n": 1 })).unwrap();
        log(&tx, 11, "b", json!({ "n": 2 })).unwrap();
        log(&tx, 12, "c", json!({ "n": 3 })).unwrap();
        tx.commit().unwrap();
        let after = log_after(store.conn(), first, 10).unwrap();
        assert_eq!(
            after.iter().map(|e| e.kind.as_str()).collect::<Vec<_>>(),
            ["b", "c"]
        );
        assert_eq!(after[0].data, json!({ "n": 2 }));
        assert_eq!(log_after(store.conn(), first, 1).unwrap().len(), 1);
    }

    #[test]
    fn an_unknown_stored_name_is_an_error_not_a_default() {
        let error = decode("later", codescope_bots_proto::Priority::parse, "priority").unwrap_err();
        assert!(error.to_string().contains("\"later\""), "{error}");
        let urgent = decode("urgent", codescope_bots_proto::Priority::parse, "priority").unwrap();
        assert_eq!(urgent, codescope_bots_proto::Priority::Urgent);
    }

    #[test]
    fn refs_round_trip() {
        assert_eq!(case_ref(41), "c_41");
        assert_eq!(parse_ref("c", "c_41"), Some(41));
        assert_eq!(parse_ref("a", &ask_ref(77)), Some(77));
        for bad in ["c41", "c_", "c_4x", "a_41", "c_-1"] {
            assert_eq!(parse_ref("c", bad), None, "{bad}");
        }
    }
}
