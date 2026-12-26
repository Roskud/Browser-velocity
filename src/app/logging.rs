//! Logging: `tracing` events go to a size-capped log file (and to stderr when
//! one is attached, e.g. during development).
//!
//! Privacy rule for call sites: never log credentials, cookies or page
//! content, and log URLs only at `debug` level or lower.

use std::{
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use tracing::Level;
use tracing_subscriber::fmt::MakeWriter;

/// The log file is rotated to `velocity.log.old` once it exceeds this size.
const MAX_LOG_BYTES: u64 = 2 * 1024 * 1024;

pub fn parse_level(value: &str) -> Option<Level> {
    let value = value.trim();
    if value.eq_ignore_ascii_case("error") {
        Some(Level::ERROR)
    } else if value.eq_ignore_ascii_case("warn") || value.eq_ignore_ascii_case("warning") {
        Some(Level::WARN)
    } else if value.eq_ignore_ascii_case("info") {
        Some(Level::INFO)
    } else if value.eq_ignore_ascii_case("debug") {
        Some(Level::DEBUG)
    } else if value.eq_ignore_ascii_case("trace") {
        Some(Level::TRACE)
    } else {
        None
    }
}

/// Wait this many more bytes before retrying a failed rotation so a locked
/// file (for example under antivirus scanning) does not thrash `rename()` on
/// every single log line.
const ROTATE_RETRY_BYTES: u64 = 64 * 1024;

/// The log file this run is writing to, and how much of it this run has
/// written so far - tracked so the cap holds during a long-lived run, not
/// only across restarts.
struct LogFile {
    file: File,
    dir: PathBuf,
    written: u64,
    next_rotate_at: u64,
    reopen_pending: bool,
}

impl LogFile {
    fn new(file: File, dir: PathBuf, written: u64) -> Self {
        Self {
            file,
            dir,
            written,
            next_rotate_at: MAX_LOG_BYTES,
            reopen_pending: false,
        }
    }

    fn write_all(&mut self, buf: &[u8]) {
        if self.file.write_all(buf).is_ok() {
            self.written = self.written.saturating_add(buf.len() as u64);
        }
        if self.written > self.next_rotate_at {
            if !self.reopen_pending {
                if let Err(err) = rotate(&self.dir) {
                    // Keep `written` intact so the cap is not forgotten; retry
                    // after a small backoff instead of failing on every line.
                    self.next_rotate_at = self.written.saturating_add(ROTATE_RETRY_BYTES);
                    eprintln!("velocity: cannot rotate log file: {err}");
                    return;
                }
                self.reopen_pending = true;
            }
            match OpenOptions::new()
                .create(true)
                .append(true)
                .open(self.dir.join("velocity.log"))
            {
                Ok(file) => {
                    self.file = file;
                    self.written = 0;
                    self.next_rotate_at = MAX_LOG_BYTES;
                    self.reopen_pending = false;
                }
                Err(err) => {
                    self.next_rotate_at = self.written.saturating_add(ROTATE_RETRY_BYTES);
                    eprintln!("velocity: cannot reopen rotated log file: {err}");
                }
            }
        }
    }

    fn flush(&mut self) {
        let _ = self.file.flush();
    }
}

#[derive(Clone)]
struct SharedFile(Arc<Mutex<Option<LogFile>>>);

struct Tee {
    file: SharedFile,
    stderr: bool,
}

impl Write for Tee {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if let Ok(mut guard) = self.file.0.lock() {
            if let Some(log) = guard.as_mut() {
                log.write_all(buf);
            }
        }
        if self.stderr {
            let _ = io::stderr().write_all(buf);
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        if let Ok(mut guard) = self.file.0.lock() {
            if let Some(log) = guard.as_mut() {
                log.flush();
            }
        }
        Ok(())
    }
}

struct TeeMaker {
    file: SharedFile,
    stderr: bool,
}

impl<'a> MakeWriter<'a> for TeeMaker {
    type Writer = Tee;

    fn make_writer(&'a self) -> Self::Writer {
        Tee {
            file: self.file.clone(),
            stderr: self.stderr,
        }
    }
}

/// Renames the log file to `.old` (replacing any previous one), making way
/// for a fresh one.
fn rotate(dir: &Path) -> io::Result<()> {
    let old = dir.join("velocity.log.old");
    if let Err(err) = fs::remove_file(&old) {
        if err.kind() != io::ErrorKind::NotFound {
            return Err(err);
        }
    }
    fs::rename(dir.join("velocity.log"), &old)
}

fn open_log_file(dir: &Path) -> io::Result<(File, PathBuf)> {
    fs::create_dir_all(dir)?;
    let path = dir.join("velocity.log");
    if fs::metadata(&path)
        .map(|m| m.len() > MAX_LOG_BYTES)
        .unwrap_or(false)
    {
        let _ = rotate(dir);
    }
    let file = OpenOptions::new().create(true).append(true).open(&path)?;
    Ok((file, path))
}

/// Installs the global logger. Returns the log file path when file logging
/// could be set up. Safe to call once; later calls are ignored.
pub fn init(logs_dir: Option<&Path>, level: Level, stderr: bool) -> Option<PathBuf> {
    let (log, path) = match logs_dir {
        Some(dir) => match open_log_file(dir) {
            Ok((file, path)) => {
                // A file this run is appending to (not freshly rotated)
                // may already hold bytes from an earlier run of this same
                // process: the running count starts from its real size,
                // not from zero, so the cap holds from here on regardless.
                let written = fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
                let log = LogFile::new(file, dir.to_path_buf(), written);
                (Some(log), Some(path))
            }
            Err(err) => {
                eprintln!("velocity: cannot open log file: {err}");
                (None, None)
            }
        },
        None => (None, None),
    };
    let file = SharedFile(Arc::new(Mutex::new(log)));
    let maker = TeeMaker {
        file: file.clone(),
        stderr,
    };
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(level)
        .with_ansi(false)
        .with_target(true)
        .with_writer(maker)
        .finish();
    if tracing::subscriber::set_global_default(subscriber).is_err() {
        return None;
    }
    install_panic_hook(file);
    path
}

/// Release builds abort on a panic (`panic = "abort"`), and a GUI program
/// has no console for the default message: without this, the browser would
/// vanish and leave no word of why. The panic is written to the log first -
/// straight into the file, not through `tracing`, so that a panic raised
/// while the log itself was being written cannot wait on its own lock.
fn install_panic_hook(file: SharedFile) {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let line = panic_line(info);
        if let Ok(mut guard) = file.0.try_lock() {
            if let Some(log) = guard.as_mut() {
                log.write_all(line.as_bytes());
                log.flush();
            }
        }
        previous(info);
    }));
}

fn panic_line(info: &std::panic::PanicHookInfo<'_>) -> String {
    let payload = info.payload();
    let message = payload
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
        .unwrap_or("(no message)");
    let location = info
        .location()
        .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
        .unwrap_or_else(|| "unknown location".into());
    let thread = std::thread::current();
    let thread = thread.name().unwrap_or("unnamed");
    let millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    format!(
        "PANIC unix_ms={millis} thread={thread} at {location}: {message} (the browser stops here)\n"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panic_is_written_to_the_log() {
        let dir = tempfile::tempdir().unwrap();
        let (file, path) = open_log_file(dir.path()).unwrap();
        let shared = SharedFile(Arc::new(Mutex::new(Some(LogFile::new(
            file,
            dir.path().to_path_buf(),
            0,
        )))));
        let previous = std::panic::take_hook();
        install_panic_hook(shared);
        let result = std::thread::Builder::new()
            .name("crasher".into())
            .spawn(|| panic!("boom {}", 7))
            .unwrap()
            .join();
        std::panic::set_hook(previous);
        assert!(result.is_err());
        let text = fs::read_to_string(path).unwrap();
        assert!(text.starts_with("PANIC "), "{text}");
        assert!(text.contains("thread=crasher"), "{text}");
        assert!(text.contains("boom 7"), "{text}");
        assert!(text.contains("logging.rs"), "{text}");
    }

    #[test]
    fn levels() {
        assert_eq!(parse_level("info"), Some(Level::INFO));
        assert_eq!(parse_level(" DEBUG "), Some(Level::DEBUG));
        assert_eq!(parse_level("warning"), Some(Level::WARN));
        assert_eq!(parse_level("verbose"), None);
    }

    #[test]
    fn oversized_log_is_rotated() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("velocity.log");
        fs::write(&path, vec![b'x'; (MAX_LOG_BYTES + 1) as usize]).unwrap();
        let (_file, opened) = open_log_file(dir.path()).unwrap();
        assert_eq!(opened, path);
        assert_eq!(fs::metadata(&path).unwrap().len(), 0);
        assert!(dir.path().join("velocity.log.old").exists());
    }

    #[test]
    fn small_log_is_appended() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("velocity.log");
        fs::write(&path, b"previous\n").unwrap();
        let (mut file, _) = open_log_file(dir.path()).unwrap();
        file.write_all(b"next\n").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "previous\nnext\n");
    }

    #[test]
    fn a_long_running_session_rotates_the_log_file_too() {
        let dir = tempfile::tempdir().unwrap();
        let (file, _path) = open_log_file(dir.path()).unwrap();
        let mut log = LogFile::new(file, dir.path().to_path_buf(), 0);
        log.write_all(&vec![b'x'; (MAX_LOG_BYTES - 1) as usize]);
        assert!(!dir.path().join("velocity.log.old").exists());

        // One more write tips the running total over the cap: the file
        // rotates mid-run, the same way restarting the process already
        // did, instead of growing without bound for the rest of it.
        log.write_all(b"one more line that tips it over\n");
        assert!(dir.path().join("velocity.log.old").exists());
        assert_eq!(
            fs::metadata(dir.path().join("velocity.log")).unwrap().len(),
            0
        );
        assert_eq!(log.written, 0);
    }

    #[test]
    fn failed_rotation_does_not_reset_written_count() {
        let dir = tempfile::tempdir().unwrap();
        let (file, _path) = open_log_file(dir.path()).unwrap();
        // Make `velocity.log.old` a non-empty directory so `remove_file` and
        // `rename` fail consistently across Windows and Unix.
        let blocker = dir.path().join("velocity.log.old");
        fs::create_dir(&blocker).unwrap();
        fs::write(blocker.join("keep"), b"x").unwrap();

        let mut log = LogFile::new(file, dir.path().to_path_buf(), MAX_LOG_BYTES);
        let line = b"still over limit\n";
        log.write_all(line);
        assert_eq!(log.written, MAX_LOG_BYTES + line.len() as u64);
        assert!(log.next_rotate_at > log.written);
    }

    #[test]
    fn rotate_replaces_existing_old_backup_and_parse_level_handles_case() {
        let dir = tempfile::tempdir().unwrap();
        let current = dir.path().join("velocity.log");
        let old = dir.path().join("velocity.log.old");
        fs::write(&old, b"ancient\n").unwrap();
        fs::write(&current, b"latest\n").unwrap();
        rotate(dir.path()).unwrap();
        assert!(!current.exists());
        assert_eq!(fs::read_to_string(&old).unwrap(), "latest\n");

        assert_eq!(parse_level("ERROR"), Some(Level::ERROR));
        assert_eq!(parse_level("warn"), Some(Level::WARN));
        assert_eq!(parse_level(" Trace "), Some(Level::TRACE));
        assert_eq!(parse_level(""), None);
    }
}
