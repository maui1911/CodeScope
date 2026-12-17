//! The host's database: SQLite in WAL mode. See `docs/bots/host-api.md` §6.

use std::path::Path;

use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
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
    r#"
CREATE TABLE host_calls (
    id        INTEGER PRIMARY KEY,
    wake_id   INTEGER NOT NULL REFERENCES wakes (id),
    call_id   TEXT,
    tool      TEXT NOT NULL,
    arguments TEXT NOT NULL,
    result    TEXT NOT NULL,
    is_error  INTEGER NOT NULL,
    at        INTEGER NOT NULL,
    UNIQUE (wake_id, call_id)
);
"#,
    r#"
CREATE TABLE memory_pending (
    id      INTEGER PRIMARY KEY,
    bot     TEXT NOT NULL,
    case_id INTEGER NOT NULL REFERENCES cases (id),
    wake_id INTEGER NOT NULL REFERENCES wakes (id),
    change  TEXT NOT NULL,
    file    TEXT NOT NULL,
    fact    TEXT NOT NULL,
    status  TEXT NOT NULL,
    at      INTEGER NOT NULL
);
CREATE INDEX memory_pending_by_bot ON memory_pending (bot, status);
"#,
    r#"
ALTER TABLE case_events ADD COLUMN watch TEXT;
"#,
    r#"
CREATE TABLE reads (
    id         INTEGER PRIMARY KEY,
    wake_id    INTEGER NOT NULL REFERENCES wakes (id),
    case_id    INTEGER NOT NULL REFERENCES cases (id),
    call_id    TEXT NOT NULL,
    read       TEXT NOT NULL,
    command    TEXT NOT NULL,
    argv       TEXT NOT NULL,
    ran_at     INTEGER NOT NULL,
    output     TEXT,
    clipped    INTEGER NOT NULL DEFAULT 0,
    failed     INTEGER NOT NULL DEFAULT 0,
    cited_at   INTEGER,
    evidence   INTEGER REFERENCES timeline (id),
    UNIQUE (wake_id, call_id)
);
CREATE INDEX reads_by_case ON reads (case_id, argv);
"#,
    r#"
CREATE TABLE proposals (
    id          INTEGER PRIMARY KEY,
    ask_id      INTEGER NOT NULL REFERENCES asks (id),
    option      TEXT NOT NULL,
    action      TEXT NOT NULL,
    effect      TEXT NOT NULL,
    body        TEXT NOT NULL,
    hash        TEXT NOT NULL,
    made_at     INTEGER NOT NULL,
    valid_until INTEGER NOT NULL,
    status      TEXT NOT NULL
);
CREATE INDEX proposals_by_ask ON proposals (ask_id, option);
CREATE TABLE approvals (
    id          INTEGER PRIMARY KEY,
    proposal_id INTEGER NOT NULL REFERENCES proposals (id),
    hash        TEXT NOT NULL,
    channel     TEXT NOT NULL,
    via         TEXT NOT NULL,
    at          INTEGER NOT NULL
);
"#,
    r#"
CREATE TABLE runs (
    id          INTEGER PRIMARY KEY,
    case_id     INTEGER NOT NULL REFERENCES cases (id),
    bot         TEXT NOT NULL,
    wake_id     INTEGER REFERENCES wakes (id),
    proposal_id INTEGER REFERENCES proposals (id),
    action      TEXT NOT NULL,
    body        TEXT NOT NULL,
    runner      TEXT NOT NULL,
    idempotent  INTEGER NOT NULL,
    status      TEXT NOT NULL,
    queued_at   INTEGER NOT NULL,
    started_at  INTEGER,
    finished_at INTEGER,
    attempts    INTEGER NOT NULL DEFAULT 0,
    exit_code   INTEGER,
    output      TEXT,
    error       TEXT
);
CREATE INDEX runs_by_status ON runs (status, id);
"#,
    r#"
ALTER TABLE runs ADD COLUMN kind TEXT NOT NULL DEFAULT 'action';
ALTER TABLE runs ADD COLUMN pinned TEXT;
"#,
    r#"
CREATE TABLE verifies (
    id                INTEGER PRIMARY KEY,
    run_id            INTEGER NOT NULL REFERENCES runs (id),
    case_id           INTEGER NOT NULL REFERENCES cases (id),
    bot               TEXT NOT NULL,
    connector         TEXT NOT NULL,
    subject           TEXT NOT NULL,
    readings          INTEGER NOT NULL,
    every             INTEGER NOT NULL,
    next_at           INTEGER NOT NULL,
    taken             TEXT NOT NULL,
    status            TEXT NOT NULL,
    resolve_when_held INTEGER NOT NULL DEFAULT 0,
    made_at           INTEGER NOT NULL,
    finished_at       INTEGER
);
CREATE INDEX verifies_due ON verifies (status, next_at);
CREATE INDEX verifies_by_case ON verifies (case_id, id);
"#,
    r#"
ALTER TABLE pairing_codes ADD COLUMN pin_hash TEXT;
ALTER TABLE devices ADD COLUMN pin_hash TEXT;
ALTER TABLE devices ADD COLUMN wrong_pins INTEGER NOT NULL DEFAULT 0;
"#,
    r#"
ALTER TABLE wakes ADD COLUMN plan_hold TEXT;
ALTER TABLE wakes ADD COLUMN plan_asked INTEGER NOT NULL DEFAULT 0;
ALTER TABLE wakes ADD COLUMN on_fallback INTEGER NOT NULL DEFAULT 0;
ALTER TABLE wakes ADD COLUMN plan_before REAL;
ALTER TABLE wakes ADD COLUMN week_before REAL;
ALTER TABLE wakes ADD COLUMN plan_used REAL;
ALTER TABLE wakes ADD COLUMN week_used REAL;
"#,
    r#"
CREATE TABLE schedules (
    bot          TEXT NOT NULL,
    watch        TEXT NOT NULL,
    last_due     INTEGER NOT NULL,
    next_due     INTEGER,
    last_outcome TEXT,
    last_at      INTEGER,
    PRIMARY KEY (bot, watch)
);
ALTER TABLE wakes ADD COLUMN cost_usd REAL;
ALTER TABLE wakes ADD COLUMN turns INTEGER;
"#,
    r#"
ALTER TABLE wakes ADD COLUMN purpose TEXT;
"#,
    r#"
CREATE TABLE cursors (
    connector  TEXT PRIMARY KEY,
    cursor     TEXT NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE TABLE drafts (
    case_id      INTEGER PRIMARY KEY REFERENCES cases (id),
    connector    TEXT NOT NULL,
    version      INTEGER NOT NULL,
    message_id   TEXT NOT NULL,
    reply        TEXT NOT NULL,
    text         TEXT NOT NULL,
    updated_at   INTEGER NOT NULL,
    mirrored_at  INTEGER,
    mirror_error TEXT,
    run_id       INTEGER
);
"#,
    r#"
ALTER TABLE drafts ADD COLUMN sent_at INTEGER;
ALTER TABLE drafts ADD COLUMN sent_run INTEGER;
ALTER TABLE drafts ADD COLUMN tidied_at INTEGER;
ALTER TABLE asks ADD COLUMN run_id INTEGER REFERENCES runs (id);
"#,
    r#"
CREATE TABLE filed (
    id          INTEGER PRIMARY KEY,
    case_id     INTEGER NOT NULL REFERENCES cases (id),
    run_id      INTEGER NOT NULL REFERENCES runs (id),
    connector   TEXT NOT NULL,
    repo        TEXT NOT NULL,
    number      INTEGER NOT NULL,
    issue_id    TEXT NOT NULL,
    url         TEXT NOT NULL,
    title       TEXT NOT NULL,
    filed_at    INTEGER NOT NULL,
    column_name TEXT,
    placed_at   INTEGER,
    place_error TEXT,
    UNIQUE (repo, number)
);
CREATE INDEX filed_by_case ON filed (case_id);
"#,
    r#"
ALTER TABLE filed ADD COLUMN polled_at INTEGER;
ALTER TABLE filed ADD COLUMN comments_since TEXT;
ALTER TABLE filed ADD COLUMN closed_at INTEGER;
"#,
    r#"
ALTER TABLE case_events ADD COLUMN quiet INTEGER NOT NULL DEFAULT 0;
"#,
    // What each mail.draft run saved, and what the host said of its send.
    r#"
CREATE TABLE draft_runs (
    run_id     INTEGER PRIMARY KEY,
    case_id    INTEGER NOT NULL REFERENCES cases (id),
    version    INTEGER NOT NULL,
    message_id TEXT NOT NULL,
    reply      TEXT NOT NULL,
    send       TEXT
);
INSERT INTO draft_runs (run_id, case_id, version, message_id, reply)
    SELECT run_id, case_id, version, message_id, reply FROM drafts WHERE run_id IS NOT NULL;
"#,
    // The issues the host reads until they are closed, whoever filed them.
    r#"
CREATE TABLE followed (
    id             INTEGER PRIMARY KEY,
    subject        TEXT NOT NULL UNIQUE,
    connector      TEXT NOT NULL,
    repo           TEXT NOT NULL,
    number         INTEGER NOT NULL,
    followed_at    INTEGER NOT NULL,
    comments_since TEXT NOT NULL,
    polled_at      INTEGER,
    closed_at      INTEGER
);
INSERT INTO followed (subject, connector, repo, number, followed_at, comments_since, polled_at,
                      closed_at)
    SELECT connector || ':' || repo || '#' || number, connector, repo, number, filed_at,
           COALESCE(comments_since, strftime('%Y-%m-%dT%H:%M:%SZ', filed_at / 1000, 'unixepoch')),
           polled_at, closed_at FROM filed ORDER BY id;
ALTER TABLE filed DROP COLUMN polled_at;
ALTER TABLE filed DROP COLUMN comments_since;
ALTER TABLE filed DROP COLUMN closed_at;
"#,
    // A phone is a device of its own kind, with codes of its own.
    r#"
ALTER TABLE devices ADD COLUMN kind TEXT NOT NULL DEFAULT 'codescope';
ALTER TABLE pairing_codes ADD COLUMN kind TEXT NOT NULL DEFAULT 'codescope';
"#,
    // A phone's passkey, and until when its last fingerprint keeps the page open.
    r#"
ALTER TABLE devices ADD COLUMN passkey_id TEXT;
ALTER TABLE devices ADD COLUMN passkey_key BLOB;
ALTER TABLE devices ADD COLUMN passkey_count INTEGER NOT NULL DEFAULT 0;
ALTER TABLE devices ADD COLUMN open_until INTEGER;
"#,
    // Which asks a channel of the owner's reach was told of, and which of those are over there.
    r#"
CREATE TABLE notices (
    ask_id  INTEGER NOT NULL REFERENCES asks (id),
    channel TEXT NOT NULL,
    told_at INTEGER NOT NULL,
    over_at INTEGER,
    PRIMARY KEY (ask_id, channel)
) WITHOUT ROWID;
CREATE INDEX notices_not_over ON notices (channel) WHERE over_at IS NULL;
"#,
    // Where a phone's notifications go. `heard`: up to which pairing it was told of new devices.
    r#"
CREATE TABLE pushes (
    device_id TEXT PRIMARY KEY REFERENCES devices (id),
    endpoint  TEXT NOT NULL,
    key       BLOB NOT NULL,
    auth      BLOB NOT NULL,
    since     INTEGER NOT NULL,
    heard     INTEGER NOT NULL,
    gone      INTEGER NOT NULL DEFAULT 0,
    problem   TEXT
);
"#,
    // Which run made a change of a connection, by what makes it the same one, so none is made
    // twice. `sure`: the owner said an unknown outcome was one.
    r#"
CREATE TABLE changes_made (
    action TEXT NOT NULL,
    same   TEXT NOT NULL,
    run_id INTEGER NOT NULL REFERENCES runs (id),
    at     INTEGER NOT NULL,
    sure   INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (action, same)
) WITHOUT ROWID;
CREATE INDEX changes_made_run ON changes_made (run_id);
"#,
    // The connections that are worked out. `case_id`: where the wakes that do it are; `chat`:
    // where the bot asked for it; `ask_id`: its form there; `fields`: what was handed in last.
    r#"
CREATE TABLE workings (
    id      INTEGER PRIMARY KEY,
    case_id INTEGER NOT NULL UNIQUE REFERENCES cases (id),
    chat    INTEGER NOT NULL REFERENCES cases (id),
    bot     TEXT NOT NULL,
    service TEXT NOT NULL,
    wants   TEXT NOT NULL,
    address TEXT,
    status  TEXT NOT NULL,
    ask_id  INTEGER REFERENCES asks (id),
    fields  TEXT,
    sources TEXT NOT NULL DEFAULT '',
    at      INTEGER NOT NULL
);
CREATE INDEX workings_chat ON workings (chat);
"#,
    // What bots ask each other. `asking`: the case a question came from; `answering`: the one
    // the other bot has for it; `open`: a question still waits for its answer.
    r#"
CREATE TABLE talks (
    id        INTEGER PRIMARY KEY,
    asking    INTEGER NOT NULL REFERENCES cases (id),
    asker     TEXT NOT NULL,
    answering INTEGER NOT NULL UNIQUE REFERENCES cases (id),
    bot       TEXT NOT NULL,
    open      INTEGER NOT NULL,
    priority  TEXT NOT NULL,
    UNIQUE (asking, bot)
);
CREATE INDEX events_by_subject ON events (connector, subject);
"#,
];

/// The host's open database.
pub struct Store {
    conn: Connection,
}

impl Store {
    /// Opens or creates the database at `path`, in WAL mode, and brings its schema up to date.
    /// A database at an older schema is copied next to itself first, as an older host refuses it
    /// from then on.
    pub fn open(path: &Path) -> Result<Self> {
        let conn = open_file(path)?;
        let version: i64 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
        if version > 0 && version < MIGRATIONS.len() as i64 {
            let copy = path.with_extension(format!("schema-{version}.db"));
            if !copy.exists() {
                // Under another name until it is whole.
                let new = copy.with_extension("db.new");
                if new.exists() {
                    std::fs::remove_file(&new)?;
                }
                conn.execute("VACUUM INTO ?1", [new.to_string_lossy()])
                    .map_err(anyhow::Error::from)
                    .and_then(|_| Ok(std::fs::rename(&new, &copy)?))
                    .with_context(|| format!("copying the database to {}", copy.display()))?;
                eprintln!("codescope-bots: copied the database to {}", copy.display());
            }
        }
        Self::ready(conn)
    }

    /// Opens the database beside a running host, as `ctl` does: it may create a new one, but
    /// refuses one at another schema, which only the host migrates.
    pub fn open_beside_host(path: &Path) -> Result<Self> {
        let conn = open_file(path)?;
        let version: i64 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
        let known = MIGRATIONS.len() as i64;
        if version != 0 && version != known {
            anyhow::bail!(
                "the database is at schema {version} and this ctl knows schema {known}; \
                 start the host of this version first, so it brings the database up to date"
            );
        }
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

    /// Starts a transaction that holds the write lock from the start, so a second writer such
    /// as `ctl` makes it wait instead of failing it halfway.
    pub fn begin(&mut self) -> Result<Transaction<'_>> {
        Ok(self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?)
    }

    /// The connection, for reads.
    pub fn conn(&self) -> &Connection {
        &self.conn
    }
}

fn open_file(path: &Path) -> Result<Connection> {
    owner_only(path).with_context(|| format!("creating {}", path.display()))?;
    let conn = Connection::open(path).with_context(|| format!("opening {}", path.display()))?;
    conn.pragma_update(None, "journal_mode", "WAL")?;
    conn.pragma_update(None, "synchronous", "FULL")?;
    Ok(conn)
}

#[cfg(unix)]
fn owner_only(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
}

#[cfg(not(unix))]
fn owner_only(_path: &Path) -> std::io::Result<()> {
    Ok(())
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
    let rows = stmt.query_map(params![seq, limit as i64], log_row)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// The log's newest entries, those before `before` when it is given, newest first.
pub fn log_newest(conn: &Connection, before: Option<i64>, limit: usize) -> Result<Vec<LogEntry>> {
    let mut stmt = conn.prepare(
        "SELECT seq, at, type, data FROM log WHERE seq < ?1 ORDER BY seq DESC LIMIT ?2",
    )?;
    let rows = stmt.query_map(params![before.unwrap_or(i64::MAX), limit as i64], log_row)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn log_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<LogEntry> {
    let data: String = row.get(3)?;
    Ok(LogEntry {
        seq: row.get(0)?,
        at: row.get(1)?,
        kind: row.get(2)?,
        data: serde_json::from_str(&data).unwrap_or(Value::Null),
    })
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
    fn the_issues_the_host_filed_before_are_followed_from_where_it_was() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("host.db");
        let before = MIGRATIONS.iter().position(|sql| sql.contains("CREATE TABLE followed"));
        {
            let conn = Connection::open(&path).unwrap();
            for sql in &MIGRATIONS[..before.unwrap()] {
                conn.execute_batch(sql).unwrap();
            }
            conn.pragma_update(None, "user_version", before.unwrap() as i64).unwrap();
            conn.pragma_update(None, "foreign_keys", false).unwrap();
            conn.execute_batch(
                "INSERT INTO filed (case_id, run_id, connector, repo, number, issue_id, url, title,
                                    filed_at, polled_at, comments_since, closed_at)
                 VALUES (1, 1, 'board', 'github/acme/portal', 11, 'a', 'u', 't', 5, 7, 's', NULL),
                        (1, 2, 'board', 'github/acme/portal', 12, 'b', 'u', 't', 6000, 8, NULL, 9)",
            )
            .unwrap();
        }
        let store = Store::open(&path).unwrap();
        let mut query = store
            .conn()
            .prepare(
                "SELECT subject, followed_at, polled_at, comments_since, closed_at FROM followed
                 ORDER BY id",
            )
            .unwrap();
        type Row = (String, i64, i64, String, Option<i64>);
        let rows: Vec<Row> = query
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        let subject = |number: u64| format!("board:github/acme/portal#{number}");
        assert_eq!(
            rows,
            [
                (subject(11), 5, 7, "s".into(), None),
                (subject(12), 6_000, 8, "1970-01-01T00:00:06Z".into(), Some(9)),
            ]
        );
    }

    #[test]
    fn an_older_schema_is_copied_before_it_is_brought_up_to_date() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("host.db");
        {
            let mut conn = Connection::open(&path).unwrap();
            let tx = conn.transaction().unwrap();
            tx.execute_batch(MIGRATIONS[0]).unwrap();
            tx.pragma_update(None, "user_version", 1).unwrap();
            tx.commit().unwrap();
        }
        // What a host that was killed while it copied left behind.
        std::fs::write(dir.path().join("host.schema-1.db.new"), "half").unwrap();
        drop(Store::open(&path).unwrap());
        let copy = Connection::open(dir.path().join("host.schema-1.db")).unwrap();
        let version: i64 = copy.pragma_query_value(None, "user_version", |r| r.get(0)).unwrap();
        assert_eq!(version, 1);
        drop(Store::open(&path).unwrap());
        let copies = std::fs::read_dir(dir.path()).unwrap().flatten();
        let copies = copies.filter(|e| e.file_name().to_string_lossy().contains("schema"));
        assert_eq!(copies.count(), 1);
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

    #[test]
    fn a_change_holds_the_write_lock_from_its_first_statement() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("host.db");
        let mut host = Store::open(&path).unwrap();
        let other = Connection::open(&path).unwrap();
        let _change = host.begin().unwrap();
        let error = other.execute_batch("BEGIN IMMEDIATE").unwrap_err();
        assert!(error.to_string().contains("locked"), "{error}");
    }

    #[test]
    fn ctl_leaves_migrating_to_the_host() {
        let dir = tempfile::tempdir().unwrap();
        let fresh = dir.path().join("fresh.db");
        Store::open_beside_host(&fresh).unwrap();
        Store::open_beside_host(&fresh).unwrap();
        let old = dir.path().join("old.db");
        Connection::open(&old)
            .unwrap()
            .pragma_update(None, "user_version", 1)
            .unwrap();
        let error = Store::open_beside_host(&old).err().unwrap();
        assert!(error.to_string().contains("schema 1"), "{error}");
        let version: i64 = Connection::open(&old)
            .unwrap()
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .unwrap();
        assert_eq!(version, 1, "the database is left as it was");
    }

    #[cfg(unix)]
    #[test]
    fn only_its_owner_can_open_the_database() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("host.db");
        std::fs::write(&path, b"").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        Store::open(&path).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}
