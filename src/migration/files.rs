//! Copies of another browser's databases.
//!
//! A database of another browser may be open in that browser right now, and
//! nothing of that browser's is to be touched. So it is never opened where
//! it lies: it is copied - together with its write-ahead log or its
//! rollback journal, which say what the latest state is - into a directory
//! of Velocity's own, the copy is read, and the copy is removed again,
//! whatever happens.
//!
//! A copy taken while the other browser writes can be inconsistent. The
//! files are looked at before and after copying, and copied again when they
//! changed in between; a copy SQLite still finds damaged when it is read is
//! taken again by the import (see `super::read_source`).
//!
//! The copy is someone else's file: its schema is not trusted, and reading
//! it is given a limited time.

use std::{
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::mpsc,
    thread,
    time::{Duration, SystemTime},
};

use rusqlite::{Connection, OpenFlags};

use super::{extensions::stays_on_this_computer, ImportError, Part};

/// The sub-directory of the profile directory the copies are made in.
const SCRATCH: &str = "import-tmp";
/// The largest database copied. Histories of long-used browsers reach
/// hundreds of megabytes.
const MAX_DATABASE_BYTES: u64 = 1024 * 1024 * 1024;
/// The largest write-ahead log or journal copied along with a database.
const MAX_LOG_BYTES: u64 = 256 * 1024 * 1024;
/// How long reading a copy may take before it is given up.
const READ_TIME_LIMIT: Duration = Duration::from_secs(120);

/// Where copies are made: a directory of Velocity's own under `own_dir`.
pub fn scratch_dir(own_dir: &Path) -> PathBuf {
    own_dir.join(SCRATCH)
}

/// Removes what an import that was cut short (a crash, the power) left.
pub fn remove_leftover_copies(own_dir: &Path) {
    let _ = fs::remove_dir_all(scratch_dir(own_dir));
}

/// How many times a copy is taken before the import makes do with the last.
const COPY_ATTEMPTS: u32 = 3;
/// The pause before a copy is taken again: the other browser is in the
/// middle of writing.
const COPY_PAUSE: Duration = Duration::from_millis(400);

/// Why a database could not be copied or opened.
#[derive(Debug, Clone)]
pub(crate) enum SnapshotError {
    /// The other browser's file could not be read.
    Unreadable(io::ErrorKind),
    /// The other browser keeps the file locked against anybody else, as a
    /// browser of the Chromium family does with its cookies while it runs -
    /// in the background too.
    Locked,
    /// Velocity's own copy could not be made: the disk is full, or the
    /// profile's folder may not be written.
    Scratch(io::ErrorKind),
    TooLarge,
    /// The copy is not a database SQLite can read.
    Unusable(String),
}

impl SnapshotError {
    pub fn for_part(self, part: Part) -> ImportError {
        match self {
            SnapshotError::Unreadable(kind) => ImportError::Unreadable(part, kind),
            SnapshotError::Locked => ImportError::Locked(part),
            SnapshotError::Scratch(kind) => ImportError::Scratch(kind),
            SnapshotError::TooLarge => ImportError::TooLarge(part),
            SnapshotError::Unusable(reason) => {
                tracing::debug!(%reason, %part, "the copy of another browser's database cannot be opened");
                ImportError::Malformed(part)
            }
        }
    }

    /// What reading the other browser's file failed with.
    fn of_source(err: io::Error) -> SnapshotError {
        // ERROR_SHARING_VIOLATION, ERROR_LOCK_VIOLATION: the file is open
        // in a way that lets nobody else in.
        if cfg!(windows) && matches!(err.raw_os_error(), Some(32 | 33)) {
            return SnapshotError::Locked;
        }
        SnapshotError::Unreadable(err.kind())
    }

    /// What writing Velocity's own copy failed with.
    fn of_copy(err: io::Error) -> SnapshotError {
        SnapshotError::Scratch(err.kind())
    }
}

impl From<io::Error> for SnapshotError {
    fn from(err: io::Error) -> Self {
        SnapshotError::of_source(err)
    }
}

/// What a database and its log looked like on disk: their sizes and times.
/// A copy taken while this changed may mix two states of the database.
fn appearance(source: &Path) -> Vec<Option<(u64, Option<SystemTime>)>> {
    [None, Some("-wal"), Some("-journal")]
        .into_iter()
        .map(|suffix| {
            let path = match suffix {
                None => source.to_path_buf(),
                Some(suffix) => with_suffix(source, suffix),
            };
            fs::symlink_metadata(path)
                .ok()
                .map(|meta| (meta.len(), meta.modified().ok()))
        })
        .collect()
}

/// A private copy of a database, open for reading. Dropping it closes the
/// copy and removes it.
pub(crate) struct Snapshot {
    dir: PathBuf,
    conn: Option<Connection>,
    /// Dropping it tells the watch over the time limit that it is over.
    _reading: Option<mpsc::Sender<()>>,
}

impl Snapshot {
    /// Copies the database at `source` into a new directory under
    /// [`scratch_dir`] and opens the copy. When the database or its log
    /// changed while it was copied, it is copied again, a few times.
    pub fn take(source: &Path, own_dir: &Path) -> Result<Snapshot, SnapshotError> {
        let mut attempt = 1;
        loop {
            let before = appearance(source);
            let snapshot = Snapshot::take_once(source, own_dir)?;
            if appearance(source) == before || attempt >= COPY_ATTEMPTS {
                return Ok(snapshot);
            }
            tracing::debug!(
                attempt,
                "another browser wrote its database while it was copied"
            );
            drop(snapshot);
            attempt += 1;
            thread::sleep(COPY_PAUSE);
        }
    }

    fn take_once(source: &Path, own_dir: &Path) -> Result<Snapshot, SnapshotError> {
        let mut name = [0u8; 8];
        let _ = getrandom::fill(&mut name);
        let name: String = name.iter().map(|byte| format!("{byte:02x}")).collect();
        let dir = scratch_dir(own_dir).join(name);
        fs::create_dir_all(&dir).map_err(SnapshotError::of_copy)?;
        // From here on the directory goes away with this value.
        let mut snapshot = Snapshot {
            dir,
            conn: None,
            _reading: None,
        };
        let copy = snapshot.dir.join("database");
        copy_limited(source, &copy, MAX_DATABASE_BYTES)?;
        // After the database, so that they cover what it was copied in the
        // middle of: the changes that have not reached the database file
        // yet (the write-ahead log), or what a change in progress has
        // overwritten (the rollback journal).
        for suffix in ["-wal", "-journal"] {
            let beside = with_suffix(source, suffix);
            match copy_limited(&beside, &with_suffix(&copy, suffix), MAX_LOG_BYTES) {
                Ok(()) => {}
                Err(SnapshotError::Unreadable(io::ErrorKind::NotFound)) => {}
                Err(SnapshotError::TooLarge) => return Err(SnapshotError::TooLarge),
                // Without it the copy is the database as its file was:
                // possibly older, possibly inconsistent - which reading it
                // will tell.
                Err(_) => {
                    let _ = fs::remove_file(with_suffix(&copy, suffix));
                }
            }
        }
        // The copy is Velocity's own file: opening it for writing lets
        // SQLite fold the log in or roll the journal back. Nothing is
        // written by the import itself.
        let conn = Connection::open_with_flags(
            &copy,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(|err| SnapshotError::Unusable(err.to_string()))?;
        // A file made to keep a query busy for ever does not get to: when
        // the time is up, whatever runs is interrupted and fails.
        let (reading, over) = mpsc::channel::<()>();
        let interrupt = conn.get_interrupt_handle();
        let watch = thread::Builder::new()
            .name("velocity-import-watch".into())
            .spawn(move || {
                if over.recv_timeout(READ_TIME_LIMIT) == Err(mpsc::RecvTimeoutError::Timeout) {
                    interrupt.interrupt();
                }
            });
        if watch.is_ok() {
            snapshot._reading = Some(reading);
        }
        // The file is somebody else's: nothing in its schema is trusted,
        // and the first read tells whether it is a database at all.
        conn.execute_batch("PRAGMA trusted_schema = OFF; PRAGMA cell_size_check = ON;")
            .and_then(|()| {
                conn.query_row("SELECT count(*) FROM sqlite_master", [], |row| {
                    row.get::<_, i64>(0)
                })
            })
            .and_then(|_| conn.execute_batch("PRAGMA query_only = ON;"))
            .map_err(|err| SnapshotError::Unusable(err.to_string()))?;
        snapshot.conn = Some(conn);
        Ok(snapshot)
    }

    pub fn conn(&self) -> &Connection {
        self.conn
            .as_ref()
            .expect("an open snapshot has a connection")
    }
}

impl Drop for Snapshot {
    fn drop(&mut self) {
        // The connection first: an open file cannot be removed on Windows.
        drop(self.conn.take());
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(suffix);
    PathBuf::from(name)
}

/// Copies at most `limit` bytes of a file that may be growing.
fn copy_limited(from: &Path, to: &Path, limit: u64) -> Result<(), SnapshotError> {
    // Nothing of another browser's is opened before the way to it - not
    // only the profile directory discovery already checked, but the file
    // itself, which can be swapped for a link between that check and this
    // read - is known to stay on this computer: a link to a share would
    // make Windows connect there by itself, with the user's own
    // credentials, for a file this import never asked to leave the disk.
    stays_on_this_computer(from).map_err(|_| SnapshotError::Unreadable(io::ErrorKind::NotFound))?;
    if !std::fs::symlink_metadata(from)?.is_file() {
        return Err(SnapshotError::Unreadable(io::ErrorKind::InvalidInput));
    }
    let mut source = File::open(from)?;
    let meta = source.metadata()?;
    if !meta.is_file() {
        return Err(SnapshotError::Unreadable(io::ErrorKind::InvalidInput));
    }
    if meta.len() > limit {
        return Err(SnapshotError::TooLarge);
    }
    let mut target = File::create(to).map_err(SnapshotError::of_copy)?;
    let mut buffer = vec![0u8; 256 * 1024];
    let mut copied = 0u64;
    loop {
        let read = source.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        copied += read as u64;
        if copied > limit {
            return Err(SnapshotError::TooLarge);
        }
        target
            .write_all(&buffer[..read])
            .map_err(SnapshotError::of_copy)?;
    }
    target.flush().map_err(SnapshotError::of_copy)?;
    Ok(())
}

/// Reads a whole file of at most `limit` bytes.
pub(crate) fn read_limited(path: &Path, limit: u64) -> Result<Vec<u8>, SnapshotError> {
    // See `copy_limited`: the same check, for the same reason.
    stays_on_this_computer(path).map_err(|_| SnapshotError::Unreadable(io::ErrorKind::NotFound))?;
    // Check file type before `File::open`: on Windows opening a directory
    // fails with `PermissionDenied` instead of reaching `metadata()`.
    if !std::fs::symlink_metadata(path)?.is_file() {
        return Err(SnapshotError::Unreadable(io::ErrorKind::InvalidInput));
    }
    let mut source = File::open(path)?;
    let meta = source.metadata()?;
    if !meta.is_file() {
        return Err(SnapshotError::Unreadable(io::ErrorKind::InvalidInput));
    }
    if meta.len() > limit {
        return Err(SnapshotError::TooLarge);
    }
    let mut bytes = Vec::new();
    Read::by_ref(&mut source)
        .take(limit.saturating_add(1))
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(SnapshotError::TooLarge);
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_snapshot_reads_a_copy_and_leaves_nothing_behind() {
        let other = tempfile::tempdir().unwrap();
        let own = tempfile::tempdir().unwrap();
        let source = other.path().join("History");
        {
            let conn = Connection::open(&source).unwrap();
            conn.execute_batch(
                "PRAGMA journal_mode = WAL;
                 CREATE TABLE urls (url TEXT);
                 INSERT INTO urls VALUES ('https://example.com/');",
            )
            .unwrap();
            // Left open on purpose in a real browser; here the log is
            // simply still there when the snapshot is taken.
            let before = fs::read(&source).unwrap();
            let snapshot = Snapshot::take(&source, own.path()).unwrap();
            let url: String = snapshot
                .conn()
                .query_row("SELECT url FROM urls", [], |row| row.get(0))
                .unwrap();
            assert_eq!(url, "https://example.com/");
            // The copy cannot be written through this connection...
            assert!(snapshot
                .conn()
                .execute("INSERT INTO urls VALUES ('x')", [])
                .is_err());
            // ...and it lies under Velocity's own directory.
            let copies: Vec<_> = fs::read_dir(scratch_dir(own.path())).unwrap().collect();
            assert_eq!(copies.len(), 1);
            drop(snapshot);
            assert_eq!(
                fs::read_dir(scratch_dir(own.path())).unwrap().count(),
                0,
                "the copy was left behind"
            );
            // The other browser's file is as it was.
            assert_eq!(fs::read(&source).unwrap(), before);
        }
        remove_leftover_copies(own.path());
        assert!(!scratch_dir(own.path()).exists());
    }

    #[test]
    fn what_is_not_a_database_is_reported_and_removed() {
        let other = tempfile::tempdir().unwrap();
        let own = tempfile::tempdir().unwrap();
        let source = other.path().join("History");
        fs::write(&source, b"this is not a database, whatever its name says").unwrap();
        let failure = Snapshot::take(&source, own.path())
            .err()
            .expect("not a database");
        assert!(matches!(failure, SnapshotError::Unusable(_)), "{failure:?}");
        assert_eq!(fs::read_dir(scratch_dir(own.path())).unwrap().count(), 0);

        let missing = Snapshot::take(&other.path().join("nothing"), own.path())
            .err()
            .expect("no such file");
        assert!(matches!(
            missing,
            SnapshotError::Unreadable(io::ErrorKind::NotFound)
        ));
    }

    #[cfg(unix)]
    #[test]
    fn a_source_file_reached_only_through_stays_on_this_computer_is_not_opened() {
        // The profile *directory* a source's path is built from is already
        // checked, elsewhere, for exactly this - but the directory being
        // real does not make the file inside it real too: a local attacker
        // could still plant the database itself, or its own `-wal`, as a
        // link to a share, after that check and before this read opens it
        // (not only before the very first one: the next import of the same
        // profile reads it again).
        //
        // `stays_on_this_computer`'s own drive-vs-share distinction only
        // exists on real Windows (see extensions.rs's own tests of it,
        // which inject a fake `starts_local` to test the link-following on
        // every platform instead of that one check); what this proves,
        // cross-platform, is the integration - that `copy_limited` and
        // `read_limited` actually call it before opening anything, by
        // giving it something it refuses for a reason every platform
        // shares instead: more links than it ever follows.
        let other = tempfile::tempdir().unwrap();
        let own = tempfile::tempdir().unwrap();
        let real = other.path().join("real");
        fs::write(&real, b"must never be reached").unwrap();
        let mut target = real;
        for n in 0..20 {
            let link = other.path().join(format!("link{n}"));
            std::os::unix::fs::symlink(&target, &link).unwrap();
            target = link;
        }

        let failure = Snapshot::take(&target, own.path())
            .err()
            .expect("too many links to follow");
        assert!(
            matches!(failure, SnapshotError::Unreadable(io::ErrorKind::NotFound)),
            "{failure:?}"
        );
        assert_eq!(
            fs::read_dir(scratch_dir(own.path())).unwrap().count(),
            0,
            "nothing at the end of the link chain was copied"
        );

        let failure = read_limited(&target, 1024).expect_err("too many links to follow");
        assert!(
            matches!(failure, SnapshotError::Unreadable(io::ErrorKind::NotFound)),
            "{failure:?}"
        );

        // An ordinary file, not a link at all, reads as normal: the check
        // does not reject every file, only one it cannot vouch for.
        let plain = other.path().join("Bookmarks");
        fs::write(&plain, b"ordinary file").unwrap();
        assert_eq!(read_limited(&plain, 1024).unwrap(), b"ordinary file");
    }

    #[test]
    fn files_larger_than_the_limit_are_not_read() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("big");
        fs::write(&file, vec![7u8; 4096]).unwrap();
        assert!(matches!(
            read_limited(&file, 4095),
            Err(SnapshotError::TooLarge)
        ));
        assert_eq!(read_limited(&file, 4096).unwrap().len(), 4096);
        let copy = dir.path().join("copy");
        assert!(matches!(
            copy_limited(&file, &copy, 100),
            Err(SnapshotError::TooLarge)
        ));
        copy_limited(&file, &copy, 4096).unwrap();
        assert_eq!(fs::read(&copy).unwrap().len(), 4096);
    }

    #[test]
    fn read_limited_and_copy_limited_refuse_directories_and_saturate_max_limit() {
        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("subdir");
        fs::create_dir(&sub).unwrap();
        let copy = dir.path().join("copy");
        assert!(matches!(
            read_limited(&sub, 1024),
            Err(SnapshotError::Unreadable(io::ErrorKind::InvalidInput))
        ));
        assert!(matches!(
            copy_limited(&sub, &copy, 1024),
            Err(SnapshotError::Unreadable(io::ErrorKind::InvalidInput))
        ));
        let plain = dir.path().join("ok.txt");
        fs::write(&plain, b"hi").unwrap();
        assert_eq!(read_limited(&plain, u64::MAX).unwrap(), b"hi");
    }
}
