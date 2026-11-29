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
    match value.trim().to_ascii_lowercase().as_str() {
        "error" => Some(Level::ERROR),
        "warn" | "warning" => Some(Level::WARN),
        "info" => Some(Level::INFO),
        "debug" => Some(Level::DEBUG),
        "trace" => Some(Level::TRACE),
        _ => None,
    }
}

#[derive(Clone)]
struct SharedFile(Arc<Mutex<Option<File>>>);

struct Tee {
    file: SharedFile,
    stderr: bool,
}

impl Write for Tee {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if let Ok(mut guard) = self.file.0.lock() {
            if let Some(file) = guard.as_mut() {
                let _ = file.write_all(buf);
            }
        }
        if self.stderr {
            let _ = io::stderr().write_all(buf);
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        if let Ok(mut guard) = self.file.0.lock() {
            if let Some(file) = guard.as_mut() {
                let _ = file.flush();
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

fn open_log_file(dir: &Path) -> io::Result<(File, PathBuf)> {
    fs::create_dir_all(dir)?;
    let path = dir.join("velocity.log");
    if fs::metadata(&path)
        .map(|m| m.len() > MAX_LOG_BYTES)
        .unwrap_or(false)
    {
        let old = dir.join("velocity.log.old");
        let _ = fs::remove_file(&old);
        let _ = fs::rename(&path, &old);
    }
    let file = OpenOptions::new().create(true).append(true).open(&path)?;
    Ok((file, path))
}

/// Installs the global logger. Returns the log file path when file logging
/// could be set up. Safe to call once; later calls are ignored.
pub fn init(logs_dir: Option<&Path>, level: Level, stderr: bool) -> Option<PathBuf> {
    let (file, path) = match logs_dir.map(open_log_file) {
        Some(Ok((file, path))) => (Some(file), Some(path)),
        Some(Err(err)) => {
            eprintln!("velocity: cannot open log file: {err}");
            (None, None)
        }
        None => (None, None),
    };
    let maker = TeeMaker {
        file: SharedFile(Arc::new(Mutex::new(file))),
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
    path
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
