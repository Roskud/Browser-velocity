//! SQLite storage: connection setup, migrations and the database worker.
//!
//! All database access goes through [`Db`], a handle to a dedicated worker
//! thread that owns the connection. The UI thread never touches the disk for
//! queries: it either blocks on a (sub-millisecond) [`Db::call`] at well-defined
//! points such as start-up, or uses [`Db::spawn`] and receives the result
//! through a callback.

pub mod migrations;

use std::{
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc, Arc,
    },
    thread,
    time::{Duration, Instant},
};

use rusqlite::Connection;

pub use migrations::{migrate, Migration, Schema, GLOBAL_SCHEMA, PROFILE_SCHEMA};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("database error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("migration {version} ({name}) failed: {source}")]
    Migration {
        version: u32,
        name: &'static str,
        source: rusqlite::Error,
    },
    #[error(
        "database schema version {found} is newer than this build supports ({supported}); \
         update Velocity Browser to open this profile"
    )]
    SchemaTooNew { found: u32, supported: u32 },
    #[error("this file is not a Velocity {expected} database")]
    WrongDatabase { expected: &'static str },
    #[error("database worker is not running")]
    Closed,
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid data: {0}")]
    Invalid(String),
}

pub type Result<T> = std::result::Result<T, Error>;

/// Milliseconds since the Unix epoch. The single timestamp format used in the
/// database and in messages exchanged with the UI.
pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Applies the connection-level settings every Velocity database uses.
fn configure(conn: &Connection) -> Result<()> {
    conn.busy_timeout(Duration::from_secs(5))?;
    // WAL keeps readers and the writer from blocking each other and makes
    // commits a sequential append; NORMAL sync is durable across application
    // crashes (and loses at most the last transactions on power failure).
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA synchronous = NORMAL;
         PRAGMA foreign_keys = ON;
         PRAGMA temp_store = MEMORY;
         PRAGMA cache_size = -4096;
         PRAGMA secure_delete = ON;",
    )?;
    // (secure_delete: what is deleted - cleared history, the record of a
    // private download - is overwritten in the file instead of merely being
    // marked free, so "cleared" also holds for someone who reads the file.)
    conn.set_prepared_statement_cache_capacity(64);
    Ok(())
}

/// Opens (creating if needed) a database file and migrates it.
///
/// Retried whole on `SQLITE_BUSY`: `configure`'s switch to WAL mode does not
/// wait on the `busy_timeout` it set a line above - SQLite returns that at
/// once instead of queuing behind it, if another connection already has the
/// file open while it is not yet in WAL mode. That only matters for
/// `global.db`, the one database more than one process can reach at once (a
/// profile's own sits behind the single-instance lock): two profiles
/// launched close enough together, both opening it for the very first time.
/// By the time this gives up retrying, the other side has normally long
/// since finished switching it.
pub fn open_connection(path: &Path, schema: &Schema) -> Result<Connection> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut wait = Duration::from_millis(5);
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match open_connection_once(path, schema) {
            Ok(conn) => return Ok(conn),
            Err(err) if is_database_busy(&err) && Instant::now() < deadline => {
                thread::sleep(wait.min(deadline.saturating_duration_since(Instant::now())));
                wait = (wait * 2).min(Duration::from_millis(200));
            }
            Err(err) => return Err(err),
        }
    }
}

fn open_connection_once(path: &Path, schema: &Schema) -> Result<Connection> {
    // SQLite can follow a substituted WAL or journal even if the primary
    // path is a normal file. Reject links and special files before opening.
    for suffix in SQLITE_SIDE_EXTS {
        match std::fs::symlink_metadata(path_with_suffix(path, suffix)) {
            Ok(meta) if meta.is_file() => {}
            Ok(_) => {
                return Err(Error::Invalid(
                    "expected a regular SQLite database or sidecar".into(),
                ))
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(err.into()),
        }
    }
    let mut conn = Connection::open(path)?;
    configure(&conn)?;
    migrations::migrate_with_backup(&mut conn, schema, Some(path))?;
    Ok(conn)
}

fn is_database_busy(err: &Error) -> bool {
    matches!(
        err,
        Error::Sqlite(rusqlite::Error::SqliteFailure(e, _))
        | Error::Migration {source: rusqlite::Error::SqliteFailure(e, _), ..}
            if matches!(
                e.code,
                rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked
            )
    )
}

fn is_sqlite_corruption(err: &rusqlite::Error) -> bool {
    matches!(
        err,
        rusqlite::Error::SqliteFailure(e, _)
            if matches!(
                e.code,
                rusqlite::ErrorCode::DatabaseCorrupt | rusqlite::ErrorCode::NotADatabase
            )
    )
}

/// Whether `err` indicates on-disk SQLite file corruption (or a non-SQLite
/// header) rather than a schema mismatch, lock contention, or I/O error.
pub fn is_corruption_error(err: &Error) -> bool {
    match err {
        Error::Sqlite(e) | Error::Migration { source: e, .. } => is_sqlite_corruption(e),
        _ => false,
    }
}

const SQLITE_SIDE_EXTS: [&str; 4] = ["-shm", "-wal", "-journal", ""];

fn path_with_suffix(path: &Path, ext: &str) -> PathBuf {
    if ext.is_empty() {
        return path.to_path_buf();
    }
    let mut name = path.as_os_str().to_os_string();
    name.push(ext);
    PathBuf::from(name)
}

/// Returns `true` if a filesystem entry (including a dangling symlink) exists
/// at `path`, distinguishing `NotFound` from permission/I/O errors.
fn path_present(path: &Path) -> std::io::Result<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(err),
    }
}

fn any_db_file_present(base: &Path) -> std::io::Result<bool> {
    for ext in SQLITE_SIDE_EXTS {
        if path_present(&path_with_suffix(base, ext))? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn pick_quarantine_target(path: &Path) -> std::io::Result<PathBuf> {
    let stamp = now_ms();
    let mut base = path.as_os_str().to_os_string();
    base.push(format!(".corrupt-{stamp}"));
    for suffix in 0u32..10_000 {
        let candidate = if suffix == 0 {
            PathBuf::from(&base)
        } else {
            let mut alt = base.clone();
            alt.push(format!("-{suffix}"));
            PathBuf::from(alt)
        };
        if !any_db_file_present(&candidate)? {
            return Ok(candidate);
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "could not allocate a free corrupt-database quarantine name",
    ))
}

fn rollback_renames<F>(moved: Vec<(PathBuf, PathBuf)>, rename: &mut F)
where
    F: FnMut(&Path, &Path) -> std::io::Result<()>,
{
    for (src, dst) in moved.into_iter().rev() {
        if let Err(err) = rename(&dst, &src) {
            tracing::error!(
                from = %dst.display(),
                to = %src.display(),
                %err,
                "failed to roll back partial database quarantine rename"
            );
        }
    }
}

fn quarantine_with_rename<F>(path: &Path, mut rename: F) -> std::io::Result<Option<PathBuf>>
where
    F: FnMut(&Path, &Path) -> std::io::Result<()>,
{
    let target = pick_quarantine_target(path)?;
    let mut moved: Vec<(PathBuf, PathBuf)> = Vec::with_capacity(SQLITE_SIDE_EXTS.len());
    // Move sidecars first and the main database file last: a hard crash mid-
    // sequence leaves the original main file in place instead of exposing
    // orphan `-wal`/`-shm` files with no database file.
    for ext in SQLITE_SIDE_EXTS {
        let src = path_with_suffix(path, ext);
        let dst = path_with_suffix(&target, ext);
        // A metadata failure is a partial quarantine failure too. Never
        // return through ? after moving an earlier sidecar.
        let result = (|| {
            if !path_present(&src)? {
                return Ok(false);
            }
            if path_present(&dst)? {
                return Err(std::io::ErrorKind::AlreadyExists.into());
            }
            rename(&src, &dst).map(|()| true)
        })();
        match result {
            Ok(true) => moved.push((src, dst)),
            Ok(false) => continue,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => {
                rollback_renames(moved, &mut rename);
                return Err(err);
            }
        }
    }
    // Fail closed if any main DB or sidecar still sits at the original path so
    // a newly created database can never inherit stale WAL/SHM files.
    if let Err(err) = any_db_file_present(path).and_then(|present| {
        if present {
            Err(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                "database or sidecar file remained after quarantine",
            ))
        } else {
            Ok(())
        }
    }) {
        rollback_renames(moved, &mut rename);
        return Err(err);
    }
    Ok((!moved.is_empty()).then_some(target))
}

/// Moves a corrupt database file (plus its `-wal` and `-shm` sidecars, if
/// present) aside to `<path>.corrupt-<timestamp>`. Picks a target free across
/// all three names, rolls back earlier moves on any partial rename failure,
/// and verifies no original file or sidecar remains before returning `Ok`.
pub fn quarantine_corrupt_database(path: &Path) -> std::io::Result<Option<PathBuf>> {
    quarantine_with_rename(path, |src, dst| std::fs::rename(src, dst))
}

/// Opens a private in-memory database (tests, private windows).
pub fn open_memory_connection(schema: &Schema) -> Result<Connection> {
    let mut conn = Connection::open_in_memory()?;
    conn.execute_batch("PRAGMA foreign_keys = ON;")?;
    conn.set_prepared_statement_cache_capacity(64);
    migrate(&mut conn, schema)?;
    Ok(conn)
}

type Work = Box<dyn FnOnce(&mut Connection) + Send + 'static>;

enum Job {
    Run(Work),
    /// Finish: fold the write-ahead log back, close the file, acknowledge.
    Close(mpsc::SyncSender<()>),
}

/// Counters describing the work done by a database worker.
#[derive(Debug, Default)]
pub struct DbStats {
    jobs: AtomicU64,
    busy_micros: AtomicU64,
    max_micros: AtomicU64,
    slow_jobs: AtomicU64,
}

/// A point-in-time copy of [`DbStats`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub struct DbStatsSnapshot {
    pub jobs: u64,
    pub busy_micros: u64,
    pub max_micros: u64,
    pub slow_jobs: u64,
}

/// Jobs slower than this are counted as slow (and logged).
const SLOW_JOB: Duration = Duration::from_millis(50);

impl DbStats {
    fn record(&self, elapsed: Duration) {
        let micros = u64::try_from(elapsed.as_micros()).unwrap_or(u64::MAX);
        self.jobs.fetch_add(1, Ordering::Relaxed);
        self.busy_micros.fetch_add(micros, Ordering::Relaxed);
        self.max_micros.fetch_max(micros, Ordering::Relaxed);
        if elapsed >= SLOW_JOB {
            self.slow_jobs.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub fn snapshot(&self) -> DbStatsSnapshot {
        DbStatsSnapshot {
            jobs: self.jobs.load(Ordering::Relaxed),
            busy_micros: self.busy_micros.load(Ordering::Relaxed),
            max_micros: self.max_micros.load(Ordering::Relaxed),
            slow_jobs: self.slow_jobs.load(Ordering::Relaxed),
        }
    }
}

/// Handle to a database worker thread. Cheap to clone; the worker stops when
/// the last handle is dropped.
#[derive(Clone)]
pub struct Db {
    tx: mpsc::Sender<Job>,
    stats: Arc<DbStats>,
    path: Option<Arc<PathBuf>>,
    closed: Arc<AtomicBool>,
}

impl std::fmt::Debug for Db {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Db").field("path", &self.path).finish()
    }
}

/// Truncates the write-ahead log on close and logs busy/error outcomes instead
/// of silently discarding them.
fn checkpoint_wal_on_close(conn: &Connection) -> Option<(i64, i64, i64)> {
    match conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| {
        Ok((
            row.get::<_, i64>(0)?,
            row.get::<_, i64>(1)?,
            row.get::<_, i64>(2)?,
        ))
    }) {
        Ok((busy, log, checkpointed)) => {
            if busy != 0 || checkpointed < log {
                tracing::warn!(
                    busy,
                    log,
                    checkpointed,
                    "WAL checkpoint on close did not complete cleanly"
                );
            } else if log > 0 {
                tracing::debug!(log, checkpointed, "WAL checkpointed on close");
            }
            Some((busy, log, checkpointed))
        }
        Err(err) => {
            tracing::warn!(%err, "WAL checkpoint on close failed");
            None
        }
    }
}

impl Db {
    /// Opens and migrates the database at `path`, then moves the connection to
    /// a new worker thread.
    pub fn open(path: &Path, schema: &Schema) -> Result<Db> {
        let conn = open_connection(path, schema)?;
        Ok(Self::start(conn, Some(path.to_path_buf())))
    }

    /// Like [`Db::open`], but if the file is corrupt (`SQLITE_CORRUPT` /
    /// `SQLITE_NOTADB`), quarantines it (with `-wal`/`-shm`) as `.corrupt-<ts>`
    /// and initializes a fresh database instead of permanently failing startup.
    /// Non-corruption errors (e.g. `SchemaTooNew`, `WrongDatabase`) are never
    /// quarantined.
    pub fn open_with_recovery(path: &Path, schema: &Schema) -> Result<(Db, Option<PathBuf>)> {
        // Guard against orphan `-wal`/`-shm`/`-journal` sidecars left by a hard
        // crash during a previous quarantine: never open a fresh DB on top of them.
        if !path_present(path)?
            && (path_present(&path_with_suffix(path, "-wal"))?
                || path_present(&path_with_suffix(path, "-shm"))?
                || path_present(&path_with_suffix(path, "-journal"))?)
        {
            let backup = quarantine_corrupt_database(path)?;
            tracing::error!(
                path = %path.display(),
                backup = ?backup,
                "orphan SQLite sidecars quarantined before creating fresh database"
            );
            let db = Db::open(path, schema)?;
            return Ok((db, backup));
        }
        match Db::open(path, schema) {
            Ok(db) => Ok((db, None)),
            Err(err) if is_corruption_error(&err) => {
                let backup = quarantine_corrupt_database(path)?;
                tracing::error!(
                    %err,
                    path = %path.display(),
                    backup = ?backup,
                    "corrupt SQLite database quarantined; recreating fresh database"
                );
                let db = Db::open(path, schema)?;
                Ok((db, backup))
            }
            Err(err) => Err(err),
        }
    }

    /// Opens a migrated in-memory database on a new worker thread.
    pub fn open_in_memory(schema: &Schema) -> Result<Db> {
        let conn = open_memory_connection(schema)?;
        Ok(Self::start(conn, None))
    }

    fn start(mut conn: Connection, path: Option<PathBuf>) -> Db {
        let (tx, rx) = mpsc::channel::<Job>();
        let stats = Arc::new(DbStats::default());
        let worker_stats = stats.clone();
        let closed = Arc::new(AtomicBool::new(false));
        let worker_closed = closed.clone();
        thread::Builder::new()
            .name("velocity-db".into())
            .spawn(move || {
                let mut close_ack = None;
                while let Ok(job) = rx.recv() {
                    let work = match job {
                        Job::Run(work) => work,
                        Job::Close(done) => {
                            close_ack = Some(done);
                            break;
                        }
                    };
                    let started = Instant::now();
                    work(&mut conn);
                    let elapsed = started.elapsed();
                    worker_stats.record(elapsed);
                    if elapsed >= SLOW_JOB {
                        tracing::warn!(
                            elapsed_ms = elapsed.as_millis() as u64,
                            "slow database job"
                        );
                    }
                }
                // Closed, or all handles are gone: fold the WAL back into the
                // main file so the profile directory is left compact, then
                // let go of the file.
                let _ = checkpoint_wal_on_close(&conn);
                drop(conn);
                worker_closed.store(true, Ordering::Release);
                if let Some(done) = close_ack {
                    let _ = done.send(());
                }
            })
            .expect("failed to spawn database worker thread");
        Db {
            tx,
            stats,
            path: path.map(Arc::new),
            closed,
        }
    }

    /// File backing this database, if any.
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref().map(|p| p.as_path())
    }

    pub fn stats(&self) -> DbStatsSnapshot {
        self.stats.snapshot()
    }

    /// Runs `f` on the worker and blocks until it returns.
    pub fn call<T, F>(&self, f: F) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce(&mut Connection) -> Result<T> + Send + 'static,
    {
        let (tx, rx) = mpsc::sync_channel(1);
        self.tx
            .send(Job::Run(Box::new(move |conn| {
                let _ = tx.send(f(conn));
            })))
            .map_err(|_| Error::Closed)?;
        rx.recv().map_err(|_| Error::Closed)?
    }

    /// Runs `f` on the worker and passes its result to `done`, which is
    /// invoked on the worker thread (typically to post the result back to the
    /// UI event loop).
    pub fn spawn<T, F, D>(&self, f: F, done: D)
    where
        T: Send + 'static,
        F: FnOnce(&mut Connection) -> Result<T> + Send + 'static,
        D: FnOnce(Result<T>) + Send + 'static,
    {
        let done = std::sync::Arc::new(std::sync::Mutex::new(Some(done)));
        let cb = std::sync::Arc::clone(&done);
        let job = Job::Run(Box::new(move |conn| {
            let result = f(conn);
            if let Some(finish) = cb.lock().unwrap_or_else(|e| e.into_inner()).take() {
                finish(result);
            }
        }));
        if self.tx.send(job).is_err() {
            tracing::error!("database worker is gone; failing job with Error::Closed");
            if let Some(finish) = done.lock().unwrap_or_else(|e| e.into_inner()).take() {
                finish(Err(Error::Closed));
            }
        }
    }

    /// Fire-and-forget write. Errors are logged.
    pub fn execute<F>(&self, what: &'static str, f: F)
    where
        F: FnOnce(&mut Connection) -> Result<()> + Send + 'static,
    {
        self.spawn(f, move |result| {
            if let Err(err) = result {
                tracing::error!(%err, what, "database write failed");
            }
        });
    }

    /// Blocks until every job queued so far has run.
    pub fn flush(&self) {
        let _ = self.call(|_| Ok(()));
    }

    /// Runs what is queued, folds the write-ahead log back into the database
    /// file and closes it; returns once that is done (or `timeout` has
    /// passed). Afterwards every handle to this database answers
    /// [`Error::Closed`]. Without it the worker finishes on its own some
    /// time after the last handle is dropped - too late for a process that
    /// is about to exit, or for a caller that wants to remove the file.
    pub fn close(&self, timeout: std::time::Duration) -> bool {
        if self.closed.load(Ordering::Acquire) {
            return true;
        }
        let (tx, rx) = mpsc::sync_channel(1);
        if self.tx.send(Job::Close(tx)).is_err() {
            if self.closed.load(Ordering::Acquire) {
                return true;
            }
            tracing::warn!(
                path = ?self.path,
                "database worker exited unexpectedly before close"
            );
            return false;
        }
        match rx.recv_timeout(timeout) {
            Ok(()) => true,
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                if self.closed.load(Ordering::Acquire) {
                    true
                } else {
                    tracing::warn!(
                        path = ?self.path,
                        "database worker exited before finishing close"
                    );
                    false
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                tracing::warn!(
                    timeout_ms = timeout.as_millis() as u64,
                    path = ?self.path,
                    "database close timed out before worker finished"
                );
                false
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn close_finishes_queued_work_and_releases_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("velocity.db");
        let db = Db::open(&path, &PROFILE_SCHEMA).unwrap();
        let other_handle = db.clone();
        for i in 0..20 {
            db.execute("insert setting", move |conn| {
                conn.execute(
                    "INSERT OR REPLACE INTO settings (key, value) VALUES (?1, 'x')",
                    [format!("k{i}")],
                )?;
                Ok(())
            });
        }
        assert!(db.close(std::time::Duration::from_secs(10)));
        // Every handle is closed now, and closing twice is harmless.
        assert!(matches!(other_handle.call(|_| Ok(())), Err(Error::Closed)));
        assert!(db.close(std::time::Duration::from_secs(1)));
        // The queued writes were done first, the write-ahead log is folded
        // back, and nothing holds the file: the directory can be removed
        // (on Windows that fails while a file in it is open).
        let wal = dir.path().join("velocity.db-wal");
        assert!(!wal.exists() || std::fs::metadata(&wal).unwrap().len() == 0);
        let conn = rusqlite::Connection::open(&path).unwrap();
        let rows: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM settings WHERE key LIKE 'k%'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(rows, 20);
        drop(conn);
        std::fs::remove_dir_all(dir.path()).unwrap();
    }

    #[test]
    fn call_runs_on_worker_and_returns_value() {
        let db = Db::open_in_memory(&PROFILE_SCHEMA).unwrap();
        let n: i64 = db
            .call(|conn| Ok(conn.query_row("SELECT COUNT(*) FROM bookmarks", [], |r| r.get(0))?))
            .unwrap();
        assert_eq!(n, 2);
        // Stats are recorded after a job returns its result; a second job
        // guarantees the first one has been counted.
        db.flush();
        assert!(db.stats().jobs >= 1);
    }

    #[test]
    fn spawn_and_execute_preserve_order() {
        let db = Db::open_in_memory(&PROFILE_SCHEMA).unwrap();
        for i in 0..50 {
            db.execute("insert setting", move |conn| {
                conn.execute(
                    "INSERT OR REPLACE INTO settings (key, value) VALUES ('k', ?1)",
                    [i.to_string()],
                )?;
                Ok(())
            });
        }
        let value: String = db
            .call(|conn| {
                Ok(
                    conn.query_row("SELECT value FROM settings WHERE key = 'k'", [], |r| {
                        r.get(0)
                    })?,
                )
            })
            .unwrap();
        assert_eq!(value, "49");
    }

    #[test]
    fn file_database_persists_and_uses_wal() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join("velocity.db");
        {
            let db = Db::open(&path, &PROFILE_SCHEMA).unwrap();
            let mode: String = db
                .call(|conn| Ok(conn.query_row("PRAGMA journal_mode", [], |r| r.get(0))?))
                .unwrap();
            assert_eq!(mode.to_lowercase(), "wal");
            db.call(|conn| {
                conn.execute("INSERT INTO settings (key, value) VALUES ('a', '1')", [])?;
                Ok(())
            })
            .unwrap();
        }
        let db = Db::open(&path, &PROFILE_SCHEMA).unwrap();
        let value: String = db
            .call(|conn| {
                Ok(
                    conn.query_row("SELECT value FROM settings WHERE key = 'a'", [], |r| {
                        r.get(0)
                    })?,
                )
            })
            .unwrap();
        assert_eq!(value, "1");
    }

    #[test]
    fn errors_propagate_to_caller() {
        let db = Db::open_in_memory(&PROFILE_SCHEMA).unwrap();
        let result: Result<()> = db.call(|conn| {
            conn.execute("INSERT INTO no_such_table VALUES (1)", [])?;
            Ok(())
        });
        assert!(matches!(result, Err(Error::Sqlite(_))));
    }

    #[test]
    fn checkpoint_wal_on_close_truncates_wal_and_reports_clean_result() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("velocity.db");
        let conn = open_connection(&path, &PROFILE_SCHEMA).unwrap();
        conn.execute("INSERT INTO settings (key, value) VALUES ('cp', '1')", [])
            .unwrap();
        let (busy, log, checkpointed) = checkpoint_wal_on_close(&conn).unwrap();
        assert_eq!(busy, 0);
        assert!(checkpointed >= log);
        drop(conn);
        let wal = dir.path().join("velocity.db-wal");
        assert!(!wal.exists() || std::fs::metadata(&wal).unwrap().len() == 0);
    }

    #[test]
    fn open_with_recovery_quarantines_corrupt_db_and_sidecars() {
        // First verify quarantine_corrupt_database() itself moves main + WAL + SHM sidecars.
        let qdir = tempfile::tempdir().unwrap();
        let qpath = qdir.path().join("velocity.db");
        let qwal = qdir.path().join("velocity.db-wal");
        let qshm = qdir.path().join("velocity.db-shm");
        std::fs::write(&qpath, b"corrupt-main").unwrap();
        std::fs::write(&qwal, b"wal-bytes").unwrap();
        std::fs::write(&qshm, b"shm-bytes").unwrap();
        let qbak = quarantine_corrupt_database(&qpath)
            .unwrap()
            .expect("quarantine should move corrupt files");
        assert_eq!(std::fs::read(&qbak).unwrap(), b"corrupt-main");
        let mut qwal_bak = qbak.as_os_str().to_os_string();
        qwal_bak.push("-wal");
        let mut qshm_bak = qbak.as_os_str().to_os_string();
        qshm_bak.push("-shm");
        assert_eq!(
            std::fs::read(PathBuf::from(qwal_bak)).unwrap(),
            b"wal-bytes"
        );
        assert_eq!(
            std::fs::read(PathBuf::from(qshm_bak)).unwrap(),
            b"shm-bytes"
        );

        // Now verify Db::open_with_recovery() quarantines a corrupt DB and opens a fresh one.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("velocity.db");
        std::fs::write(&path, b"not a valid sqlite database header!").unwrap();

        let (db, backup) = Db::open_with_recovery(&path, &PROFILE_SCHEMA).unwrap();
        let backup = backup.expect("corrupt DB should be quarantined");
        assert!(backup.is_file());
        assert_eq!(
            std::fs::read(&backup).unwrap(),
            b"not a valid sqlite database header!"
        );
        assert_eq!(
            db.call(|conn| migrations::schema_version(conn)).unwrap(),
            PROFILE_SCHEMA.migrations.last().unwrap().version
        );
        assert!(db.close(Duration::from_secs(5)));

        // Non-corruption errors (WrongDatabase / SchemaTooNew) must never be quarantined.
        let wrong = Db::open_with_recovery(&path, &GLOBAL_SCHEMA);
        assert!(matches!(wrong, Err(Error::WrongDatabase { .. })));
        let corrupt_copies: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().contains(".corrupt-"))
            .collect();
        assert_eq!(corrupt_copies.len(), 1);
    }

    #[test]
    fn quarantine_rolls_back_all_moves_on_partial_rename_failure() {
        for fail_on in [2usize, 3] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("velocity.db");
            let wal = path_with_suffix(&path, "-wal");
            let shm = path_with_suffix(&path, "-shm");
            std::fs::write(&path, b"main-data").unwrap();
            std::fs::write(&wal, b"wal-data").unwrap();
            std::fs::write(&shm, b"shm-data").unwrap();

            let mut calls = 0usize;
            let result = quarantine_with_rename(&path, |src, dst| {
                // Only fail forward moves (into `.corrupt-*`), never rollback moves.
                if dst.to_string_lossy().contains(".corrupt-") {
                    calls += 1;
                    if calls == fail_on {
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::PermissionDenied,
                            "simulated lock",
                        ));
                    }
                }
                std::fs::rename(src, dst)
            });
            assert_eq!(
                result.unwrap_err().kind(),
                std::io::ErrorKind::PermissionDenied,
                "fail_on={fail_on}"
            );
            assert_eq!(std::fs::read(&path).unwrap(), b"main-data");
            assert_eq!(std::fs::read(&wal).unwrap(), b"wal-data");
            assert_eq!(std::fs::read(&shm).unwrap(), b"shm-data");
            let leftovers: Vec<_> = std::fs::read_dir(dir.path())
                .unwrap()
                .flatten()
                .filter(|e| e.file_name().to_string_lossy().contains(".corrupt-"))
                .collect();
            assert!(leftovers.is_empty(), "fail_on={fail_on}");
        }
    }

    #[test]
    fn quarantine_avoids_sidecar_name_collision() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("velocity.db");
        let wal = path_with_suffix(&path, "-wal");
        std::fs::write(&path, b"main").unwrap();
        std::fs::write(&wal, b"wal").unwrap();

        // Pre-occupy `<base>-wal` without `<base>` for the current millisecond.
        let occupied = pick_quarantine_target(&path).unwrap();
        let occupied_wal = path_with_suffix(&occupied, "-wal");
        std::fs::write(&occupied_wal, b"previous-corrupt-wal").unwrap();

        let next = pick_quarantine_target(&path).unwrap();
        assert_ne!(next, occupied);
        assert_eq!(
            std::fs::read(&occupied_wal).unwrap(),
            b"previous-corrupt-wal"
        );
    }

    #[test]
    fn open_with_recovery_quarantines_orphan_sidecars_before_creating_fresh_db() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("velocity.db");
        let wal = path_with_suffix(&path, "-wal");
        let shm = path_with_suffix(&path, "-shm");
        // No main `velocity.db`, only stale sidecars from a crashed prior move.
        std::fs::write(&wal, b"stale-wal-bytes").unwrap();
        std::fs::write(&shm, b"stale-shm-bytes").unwrap();

        let (db, backup) = Db::open_with_recovery(&path, &PROFILE_SCHEMA).unwrap();
        let backup = backup.expect("orphan sidecars should be quarantined");
        assert!(!backup.exists());
        assert_eq!(
            std::fs::read(path_with_suffix(&backup, "-wal")).unwrap(),
            b"stale-wal-bytes"
        );
        assert_eq!(
            std::fs::read(path_with_suffix(&backup, "-shm")).unwrap(),
            b"stale-shm-bytes"
        );
        assert_eq!(
            db.call(|conn| migrations::schema_version(conn)).unwrap(),
            PROFILE_SCHEMA.migrations.last().unwrap().version
        );
        assert!(db.close(Duration::from_secs(5)));
    }

    #[test]
    fn is_corruption_error_matches_migration_wrapped_sqlite_corruption() {
        for code in [rusqlite::ffi::SQLITE_CORRUPT, rusqlite::ffi::SQLITE_NOTADB] {
            let sqlite_err = rusqlite::Error::SqliteFailure(rusqlite::ffi::Error::new(code), None);
            assert!(is_corruption_error(&Error::Migration {
                version: 7,
                name: "test",
                source: sqlite_err,
            }));
        }
        let syntax_err = rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_ERROR),
            None,
        );
        assert!(!is_corruption_error(&Error::Migration {
            version: 7,
            name: "test",
            source: syntax_err,
        }));
        assert!(!is_corruption_error(&Error::SchemaTooNew {
            found: 99,
            supported: 10,
        }));
        assert!(!is_corruption_error(&Error::WrongDatabase {
            expected: "profile",
        }));
    }

    #[test]
    fn concurrent_close_reports_success_for_all_callers() {
        let db = Db::open_in_memory(&PROFILE_SCHEMA).unwrap();
        let handles: Vec<_> = (0..4)
            .map(|_| {
                let handle = db.clone();
                thread::spawn(move || handle.close(Duration::from_secs(5)))
            })
            .collect();
        for handle in handles {
            assert!(handle.join().unwrap());
        }
        assert!(db.close(Duration::from_secs(1)));
        assert!(matches!(db.call(|_| Ok(())), Err(Error::Closed)));
    }

    #[test]
    fn close_reports_false_after_worker_panic() {
        let db = Db::open_in_memory(&PROFILE_SCHEMA).unwrap();
        let res: Result<()> = db.call(|_| panic!("simulated db worker panic"));
        assert!(matches!(res, Err(Error::Closed)));
        assert!(!db.close(Duration::from_secs(1)));
    }

    #[test]
    fn is_database_busy_matches_busy_and_locked_but_not_corruption() {
        for code in [rusqlite::ffi::SQLITE_BUSY, rusqlite::ffi::SQLITE_LOCKED] {
            let err = Error::Sqlite(rusqlite::Error::SqliteFailure(
                rusqlite::ffi::Error::new(code),
                None,
            ));
            assert!(is_database_busy(&err));
            assert!(!is_corruption_error(&err));
        }
        let corrupt = Error::Sqlite(rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CORRUPT),
            None,
        ));
        assert!(!is_database_busy(&corrupt));
        assert!(is_corruption_error(&corrupt));
    }

    #[test]
    fn quarantine_fails_closed_and_rolls_back_if_original_sidecar_remains() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("velocity.db");
        let wal = path_with_suffix(&path, "-wal");
        let shm = path_with_suffix(&path, "-shm");
        std::fs::write(&path, b"main-orig").unwrap();
        std::fs::write(&wal, b"wal-orig").unwrap();
        std::fs::write(&shm, b"shm-orig").unwrap();

        // Simulate a filesystem race where moving `-wal` leaves a file at the
        // original `-wal` path; quarantine must fail closed and roll back.
        let result = quarantine_with_rename(&path, |src, dst| {
            let src_str = src.to_string_lossy();
            let dst_str = dst.to_string_lossy();
            if dst_str.contains(".corrupt-") && src_str.ends_with("-wal") {
                std::fs::copy(src, dst)?;
                return Ok(());
            }
            std::fs::rename(src, dst)
        });
        assert_eq!(
            result.unwrap_err().kind(),
            std::io::ErrorKind::AlreadyExists
        );
        assert_eq!(std::fs::read(&path).unwrap(), b"main-orig");
        assert_eq!(std::fs::read(&wal).unwrap(), b"wal-orig");
        assert_eq!(std::fs::read(&shm).unwrap(), b"shm-orig");
        let leftovers: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().contains(".corrupt-"))
            .collect();
        assert!(leftovers.is_empty());
    }

    #[test]
    fn open_with_recovery_quarantines_single_orphan_wal_or_shm() {
        for ext in ["-wal", "-shm"] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("velocity.db");
            let sidecar = path_with_suffix(&path, ext);
            std::fs::write(&sidecar, b"orphan-sidecar").unwrap();

            let (db, backup) = Db::open_with_recovery(&path, &PROFILE_SCHEMA).unwrap();
            let backup = backup.expect("single orphan sidecar should be quarantined");
            assert!(!backup.exists());
            assert_eq!(
                std::fs::read(path_with_suffix(&backup, ext)).unwrap(),
                b"orphan-sidecar"
            );
            assert_eq!(
                db.call(|conn| migrations::schema_version(conn)).unwrap(),
                PROFILE_SCHEMA.migrations.last().unwrap().version
            );
            assert!(db.close(Duration::from_secs(5)));
        }
    }

    #[test]
    fn open_connection_succeeds_after_brief_write_lock_releases() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("global.db");
        {
            let conn = open_connection(&path, &GLOBAL_SCHEMA).unwrap();
            drop(conn);
        }
        let holder = Connection::open(&path).unwrap();
        holder.busy_timeout(Duration::from_secs(5)).unwrap();
        holder
            .execute_batch(
                "BEGIN IMMEDIATE;
                 INSERT INTO global_settings (key, value) VALUES ('lock_test', '1');",
            )
            .unwrap();

        let opener_path = path.clone();
        let opener = thread::spawn(move || open_connection(&opener_path, &GLOBAL_SCHEMA));
        thread::sleep(Duration::from_millis(80));
        holder.execute_batch("COMMIT;").unwrap();
        drop(holder);

        let opened = opener.join().unwrap().unwrap();
        let value: String = opened
            .query_row(
                "SELECT value FROM global_settings WHERE key = 'lock_test'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(value, "1");
    }

    #[test]
    fn open_with_recovery_preserves_schema_too_new_and_recovers_truncated_header() {
        let dir = tempfile::tempdir().unwrap();
        let too_new = dir.path().join("future.db");
        {
            let conn = open_connection(&too_new, &GLOBAL_SCHEMA).unwrap();
            conn.execute_batch("PRAGMA user_version = 9999;").unwrap();
        }
        let err = Db::open_with_recovery(&too_new, &GLOBAL_SCHEMA).unwrap_err();
        assert!(matches!(
            err,
            Error::SchemaTooNew {
                found: 9999,
                supported: 1
            }
        ));
        let corrupt_copies: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().contains(".corrupt-"))
            .collect();
        assert!(corrupt_copies.is_empty());

        // Truncated SQLite header bytes with WAL/SHM sidecars are quarantined cleanly.
        let truncated = dir.path().join("truncated.db");
        std::fs::write(&truncated, b"SQLite format 3\0partial").unwrap();
        std::fs::write(path_with_suffix(&truncated, "-wal"), b"wal").unwrap();
        std::fs::write(path_with_suffix(&truncated, "-shm"), b"shm").unwrap();
        let (db, backup) = Db::open_with_recovery(&truncated, &PROFILE_SCHEMA).unwrap();
        let backup = backup.expect("truncated database should be quarantined");
        assert!(backup.is_file());
        assert_eq!(
            db.call(|conn| migrations::schema_version(conn)).unwrap(),
            PROFILE_SCHEMA.migrations.last().unwrap().version
        );
        assert!(db.close(Duration::from_secs(5)));
    }

    #[test]
    fn quarantine_corrupt_database_returns_none_when_no_files_exist() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("missing.db");
        assert_eq!(quarantine_corrupt_database(&path).unwrap(), None);
    }

    #[test]
    fn db_stats_tracks_jobs_and_saturates_micros() {
        let stats = DbStats::default();
        stats.record(Duration::from_micros(120));
        stats.record(SLOW_JOB);
        let snap = stats.snapshot();
        assert_eq!(snap.jobs, 2);
        assert_eq!(snap.slow_jobs, 1);
        assert!(snap.max_micros >= 50_000);
        assert!(snap.busy_micros >= 50_120);
    }

    #[test]
    fn open_connection_sets_required_pragmas_and_does_not_retry_corruption() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pragmas.db");
        let conn = open_connection(&path, &PROFILE_SCHEMA).unwrap();
        let fk: i64 = conn
            .query_row("PRAGMA foreign_keys", [], |r| r.get(0))
            .unwrap();
        let sd: i64 = conn
            .query_row("PRAGMA secure_delete", [], |r| r.get(0))
            .unwrap();
        let jm: String = conn
            .query_row("PRAGMA journal_mode", [], |r| r.get(0))
            .unwrap();
        assert_eq!(fk, 1);
        assert_eq!(sd, 1);
        assert_eq!(jm.to_ascii_lowercase(), "wal");
        drop(conn);

        let corrupt = dir.path().join("bad.db");
        std::fs::write(&corrupt, b"corrupt-header-bytes").unwrap();
        let started = Instant::now();
        let err = open_connection(&corrupt, &PROFILE_SCHEMA).unwrap_err();
        assert!(is_corruption_error(&err));
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn quarantine_fails_cleanly_on_first_rename_and_tolerates_rollback_errors() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("velocity.db");
        let wal = path_with_suffix(&path, "-wal");
        std::fs::write(&path, b"main").unwrap();
        std::fs::write(&wal, b"wal").unwrap();

        let mut forward = 0usize;
        let err = quarantine_with_rename(&path, |src, dst| {
            if dst.to_string_lossy().contains(".corrupt-") {
                forward += 1;
                if forward == 1 {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::PermissionDenied,
                        "locked first sidecar",
                    ));
                }
            }
            std::fs::rename(src, dst)
        })
        .unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);
        assert!(path.is_file() && wal.is_file());

        // Partial move succeeds, next move fails, and rollback also fails: must return original err without panic.
        let mut forward2 = 0usize;
        let err2 = quarantine_with_rename(&path, |src, dst| {
            if dst.to_string_lossy().contains(".corrupt-") {
                forward2 += 1;
                if forward2 == 2 {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::PermissionDenied,
                        "locked main db",
                    ));
                }
                return std::fs::rename(src, dst);
            }
            Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "rollback failed",
            ))
        })
        .unwrap_err();
        assert_eq!(err2.kind(), std::io::ErrorKind::PermissionDenied);
    }

    #[test]
    fn db_spawn_execute_and_flush_after_close_do_not_panic() {
        let db = Db::open_in_memory(&PROFILE_SCHEMA).unwrap();
        assert!(db.close(Duration::from_secs(5)));
        let done_called = Arc::new(AtomicBool::new(false));
        let flag = done_called.clone();
        db.spawn(
            |_| Ok(()),
            move |_| {
                flag.store(true, Ordering::Relaxed);
            },
        );
        db.execute("after close", |_| Ok(()));
        db.flush();
        assert!(!done_called.load(Ordering::Relaxed));
        assert!(db.close(Duration::from_secs(1)));
    }

    #[test]
    fn db_stats_handles_extreme_duration_without_overflow() {
        let stats = DbStats::default();
        stats.record(Duration::MAX);
        let snap = stats.snapshot();
        assert_eq!(snap.jobs, 1);
        assert_eq!(snap.slow_jobs, 1);
        assert_eq!(snap.max_micros, u64::MAX);
        assert_eq!(snap.busy_micros, u64::MAX);
    }

    #[test]
    fn open_with_recovery_quarantines_orphan_journal_before_creating_fresh_db() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("velocity.db");
        let journal = path_with_suffix(&path, "-journal");
        std::fs::write(&journal, b"stale-hot-journal").unwrap();

        let (db, backup) = Db::open_with_recovery(&path, &PROFILE_SCHEMA).unwrap();
        let backup = backup.expect("orphan journal should be quarantined");
        assert!(!journal.exists());
        assert_eq!(
            std::fs::read(path_with_suffix(&backup, "-journal")).unwrap(),
            b"stale-hot-journal"
        );
        assert_eq!(
            db.call(|conn| migrations::schema_version(conn)).unwrap(),
            PROFILE_SCHEMA.migrations.last().unwrap().version
        );
        assert!(db.close(Duration::from_secs(5)));
    }

    #[test]
    fn quarantine_moves_all_sidecars_including_journal_and_avoids_conflicts() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("velocity.db");
        let mut backups = Vec::new();
        for round in 0..3 {
            std::fs::write(&path, format!("main-{round}")).unwrap();
            std::fs::write(path_with_suffix(&path, "-wal"), format!("wal-{round}")).unwrap();
            std::fs::write(path_with_suffix(&path, "-shm"), format!("shm-{round}")).unwrap();
            std::fs::write(
                path_with_suffix(&path, "-journal"),
                format!("journal-{round}"),
            )
            .unwrap();
            let bak = quarantine_corrupt_database(&path).unwrap().unwrap();
            assert!(!any_db_file_present(&path).unwrap());
            assert_eq!(
                std::fs::read(&bak).unwrap(),
                format!("main-{round}").as_bytes()
            );
            assert_eq!(
                std::fs::read(path_with_suffix(&bak, "-journal")).unwrap(),
                format!("journal-{round}").as_bytes()
            );
            backups.push(bak);
        }
        let unique: std::collections::HashSet<_> = backups.iter().collect();
        assert_eq!(unique.len(), 3);
    }

    #[test]
    fn db_close_times_out_while_worker_blocked_then_succeeds_cleanly() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("blocked.db");
        let db = Db::open(&path, &PROFILE_SCHEMA).unwrap();
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        db.spawn(
            move |conn| {
                let _ = entered_tx.send(());
                let _ = release_rx.recv();
                conn.execute(
                    "INSERT INTO settings (key, value) VALUES ('after', '1')",
                    [],
                )?;
                Ok(())
            },
            |_| {},
        );
        entered_rx.recv().unwrap();
        // Close with a tiny timeout while the worker is blocked must return false.
        assert!(!db.close(Duration::from_millis(15)));
        release_tx.send(()).unwrap();
        assert!(db.close(Duration::from_secs(5)));
        let conn = Connection::open(&path).unwrap();
        let val: String = conn
            .query_row("SELECT value FROM settings WHERE key = 'after'", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(val, "1");
    }

    #[test]
    fn open_with_recovery_quarantines_corrupt_main_with_wal_shm_and_journal() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("velocity.db");
        let wal = path_with_suffix(&path, "-wal");
        let shm = path_with_suffix(&path, "-shm");
        let journal = path_with_suffix(&path, "-journal");
        std::fs::write(&path, b"not a valid sqlite database header!").unwrap();
        std::fs::write(&wal, b"corrupt-wal").unwrap();
        std::fs::write(&shm, b"corrupt-shm").unwrap();
        std::fs::write(&journal, b"corrupt-journal").unwrap();

        let (db, backup) = Db::open_with_recovery(&path, &PROFILE_SCHEMA).unwrap();
        let backup = backup.expect("corrupt db with sidecars should be quarantined");
        assert_eq!(
            std::fs::read(&backup).unwrap(),
            b"not a valid sqlite database header!"
        );
        // SQLite may unlink invalid sidecars while closing the failed SQLITE_NOTADB
        // handle; any sidecar that survived into quarantine must keep its exact bytes.
        for (ext, expected) in [
            ("-wal", b"corrupt-wal".as_slice()),
            ("-shm", b"corrupt-shm".as_slice()),
            ("-journal", b"corrupt-journal".as_slice()),
        ] {
            let sidecar_bak = path_with_suffix(&backup, ext);
            if sidecar_bak.exists() {
                assert_eq!(std::fs::read(&sidecar_bak).unwrap(), expected);
            }
        }
        assert!(!journal.exists());
        assert_eq!(
            db.call(|conn| migrations::schema_version(conn)).unwrap(),
            PROFILE_SCHEMA.migrations.last().unwrap().version
        );
        assert!(db.close(Duration::from_secs(5)));
    }

    #[test]
    fn quarantine_rolls_back_all_moved_sidecars_when_journal_move_fails() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("velocity.db");
        let wal = path_with_suffix(&path, "-wal");
        let shm = path_with_suffix(&path, "-shm");
        let journal = path_with_suffix(&path, "-journal");
        std::fs::write(&path, b"main-keep").unwrap();
        std::fs::write(&wal, b"wal-keep").unwrap();
        std::fs::write(&shm, b"shm-keep").unwrap();
        std::fs::write(&journal, b"journal-keep").unwrap();

        let err = quarantine_with_rename(&path, |src, dst| {
            let src_str = src.to_string_lossy();
            let dst_str = dst.to_string_lossy();
            if dst_str.contains(".corrupt-") && src_str.ends_with("-journal") {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "simulated journal lock",
                ));
            }
            std::fs::rename(src, dst)
        })
        .unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);
        assert_eq!(std::fs::read(&path).unwrap(), b"main-keep");
        assert_eq!(std::fs::read(&wal).unwrap(), b"wal-keep");
        assert_eq!(std::fs::read(&shm).unwrap(), b"shm-keep");
        assert_eq!(std::fs::read(&journal).unwrap(), b"journal-keep");
        let leftovers: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().contains(".corrupt-"))
            .collect();
        assert!(leftovers.is_empty());
    }

    #[test]
    fn open_with_recovery_refuses_non_regular_sidecar_without_quarantine() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("velocity.db");
        let _ = Connection::open(&path).unwrap();
        let wal_dir = path_with_suffix(&path, "-wal");
        std::fs::create_dir(&wal_dir).unwrap();

        let err = Db::open_with_recovery(&path, &PROFILE_SCHEMA).unwrap_err();
        assert!(
            matches!(err, Error::Invalid(_)),
            "unexpected error: {err:?}"
        );
        assert!(wal_dir.is_dir());
        assert!(path.is_file());
    }
}
