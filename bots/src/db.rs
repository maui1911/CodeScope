//! The database as the server uses it: one thread writes, and every read opens a connection of
//! its own, which WAL lets run beside the writer. See `docs/bots/host-api.md` §6.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

use anyhow::{Result, anyhow};
use rusqlite::{Connection, OpenFlags, Transaction};
use tokio::sync::{oneshot, watch};

use crate::store::{self, Store};

type Job = Box<dyn FnOnce(&mut Store) + Send>;

/// The host's database, shared by the server's tasks.
pub struct Db {
    path: PathBuf,
    jobs: mpsc::Sender<Job>,
    seq: watch::Sender<i64>,
}

impl Db {
    /// Opens the database at `path`, bringing its schema up to date, and starts its writer.
    pub fn open(path: &Path) -> Result<Self> {
        let store = Store::open(path)?;
        let last = store::last_seq(store.conn())?;
        let (jobs, queue) = mpsc::channel::<Job>();
        std::thread::Builder::new()
            .name("codescope-bots-db".into())
            .spawn(move || {
                let mut store = store;
                for job in queue {
                    if catch_unwind(AssertUnwindSafe(|| job(&mut store))).is_err() {
                        eprintln!("codescope-bots: a database change panicked and was rolled back");
                    }
                }
            })?;
        Ok(Db {
            path: path.to_path_buf(),
            jobs,
            seq: watch::Sender::new(last),
        })
    }

    /// Runs `change` in one transaction on the writer; it commits only when `change` succeeds.
    pub async fn write<R, F>(&self, change: F) -> Result<R>
    where
        R: Send + 'static,
        F: FnOnce(&Transaction) -> Result<R> + Send + 'static,
    {
        let (reply, answer) = oneshot::channel();
        let seq = self.seq.clone();
        let job: Job = Box::new(move |store: &mut Store| {
            let result = commit(store, change);
            if result.is_ok()
                && let Ok(last) = store::last_seq(store.conn())
            {
                note(&seq, last);
            }
            let _ = reply.send(result);
        });
        self.jobs
            .send(job)
            .map_err(|_| anyhow!("the database writer stopped"))?;
        answer
            .await
            .map_err(|_| anyhow!("the database change did not finish"))?
    }

    /// Runs `query` on a read-only connection of its own, off the async threads.
    pub async fn read<R, F>(&self, query: F) -> Result<R>
    where
        R: Send + 'static,
        F: FnOnce(&Connection) -> Result<R> + Send + 'static,
    {
        let path = self.path.clone();
        tokio::task::spawn_blocking(move || query(&open_reader(&path)?)).await?
    }

    /// Follows the last `seq` in the log, written by this process or another, such as `ctl`.
    pub fn changes(&self) -> watch::Receiver<i64> {
        self.seq.subscribe()
    }

    /// Notes the last `seq` read from the log, so a change another process wrote reaches the
    /// streams.
    pub fn saw(&self, last: i64) {
        note(&self.seq, last);
    }
}

fn note(seq: &watch::Sender<i64>, last: i64) {
    seq.send_if_modified(|current| {
        let newer = last > *current;
        if newer {
            *current = last;
        }
        newer
    });
}

fn commit<R>(store: &mut Store, change: impl FnOnce(&Transaction) -> Result<R>) -> Result<R> {
    let tx = store.begin()?;
    let result = change(&tx)?;
    tx.commit()?;
    Ok(result)
}

fn open_reader(path: &Path) -> Result<Connection> {
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    conn.busy_timeout(Duration::from_secs(5))?;
    Ok(conn)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn a_write_commits_and_moves_the_seq_a_failed_one_leaves_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("host.db")).unwrap();
        let mut changes = db.changes();
        let seq = db
            .write(|tx| store::log(tx, 1, "test", json!({})))
            .await
            .unwrap();
        assert!(changes.has_changed().unwrap());
        assert_eq!(*changes.borrow_and_update(), seq);
        let failed = db
            .write(|tx| -> Result<()> {
                store::log(tx, 2, "test", json!({}))?;
                anyhow::bail!("no")
            })
            .await;
        assert!(failed.is_err());
        assert!(!changes.has_changed().unwrap());
        let last = db.read(store::last_seq).await.unwrap();
        assert_eq!(last, seq);
    }

    #[tokio::test]
    async fn a_panicking_change_leaves_the_writer_running() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("host.db")).unwrap();
        let panicked = db.write(|_| -> Result<()> { panic!("boom") }).await;
        assert!(panicked.is_err());
        db.write(|tx| store::log(tx, 1, "test", json!({})))
            .await
            .unwrap();
    }
}
