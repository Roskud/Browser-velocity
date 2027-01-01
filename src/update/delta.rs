//! Updating by the files that changed - not by the whole installer.
//!
//! Every release carries `update-manifest.json`: each file of the installed
//! browser, with its size and SHA-256. The browser compares that list with
//! its own folder and fetches only the files that differ - usually just
//! `velocity.exe`, a few MB, instead of an installer of over 100 MB - out of
//! the release's portable ZIP, one HTTP `Range` request per file. Each file
//! fetched is unpacked and checked against the manifest, and the manifest
//! itself against the release's `SHA256SUMS.txt`, so nothing unchecked is
//! ever put in place.
//!
//! Putting the files in place happens in a fresh start of the browser, before
//! anything else of it runs ([`apply_pending`]): files in use are renamed out
//! of the way (Windows allows that, where it refuses to overwrite them), the
//! new ones moved in, and if any step fails everything done so far is undone.
//! The renamed old files are removed at a later start ([`cleanup`]).
//!
//! This module is the pure part, file system aside: reading the manifest and
//! the ZIP's directory, planning, staging and applying. The fetching is in
//! [`super::fetch_delta`].

use std::{
    collections::HashSet,
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

/// The manifest's file name among a release's files.
pub const MANIFEST_FILE: &str = "update-manifest.json";
/// The folder, inside the browser's own, that holds an update being put in
/// place.
pub const STAGING_DIR: &str = ".velocity-update";
/// What a file replaced by an update is renamed to, until it can be removed.
pub const OLD_SUFFIX: &str = ".velocity-old";
/// The file, in the staging folder, that says what is to be put in place.
const PENDING_FILE: &str = "pending.json";
/// Left behind when putting an update in place failed: the next update of
/// that version is made with the installer instead.
pub const FAILED_MARKER: &str = ".velocity-update-failed";
/// Write-ahead journal recording file swaps so an interrupted apply can be
/// rolled back cleanly on the next startup.
const JOURNAL_FILE: &str = ".velocity-update-journal.json";

/// The most files a manifest may list.
const MAX_FILES: usize = 512;
/// The largest single file (CEF's library is about 200 MB).
pub const MAX_FILE_BYTES: u64 = 1024 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DeltaError {
    #[error("the update manifest could not be read: {0}")]
    Manifest(String),
    #[error("the release archive could not be read: {0}")]
    Archive(String),
    #[error("a file of the update does not match its checksum: {0}")]
    Mismatch(String),
    #[error("{0}")]
    Io(String),
}

impl From<io::Error> for DeltaError {
    fn from(err: io::Error) -> Self {
        DeltaError::Io(err.to_string())
    }
}

/// One file of the installed browser.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileEntry {
    /// Relative to the browser's folder, with `/` between folders.
    pub path: String,
    pub size: u64,
    /// Lower-case hex.
    pub sha256: String,
}

/// What `update-manifest.json` says.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    pub version: String,
    /// The release file the files are taken from (the portable ZIP).
    pub archive: String,
    pub files: Vec<FileEntry>,
}

fn is_windows_reserved_name(part: &str) -> bool {
    let stem = part.split('.').next().unwrap_or(part);
    matches!(
        stem.to_ascii_uppercase().as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

/// Is `path` a plain relative path inside the browser's folder - nothing
/// that could lead out of it or name something odd?
pub fn safe_path(path: &str) -> bool {
    if path.is_empty() || path.len() > 200 || path.starts_with('/') {
        return false;
    }
    let mut count = 0usize;
    path.split('/').all(|part| {
        count += 1;
        count <= 3
            && !part.is_empty()
            && part != "."
            && part != ".."
            && !part.starts_with('.')
            && !part.ends_with('.')
            && !part.ends_with(OLD_SUFFIX)
            && !is_windows_reserved_name(part)
            && part
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    })
}

fn is_hex_digest(text: &str) -> bool {
    text.len() == 64 && text.chars().all(|c| matches!(c, '0'..='9' | 'a'..='f'))
}

/// Reads and checks a manifest: every path safe and listed once, every
/// digest well-formed, sizes within bounds.
pub fn parse_manifest(bytes: &[u8]) -> Result<Manifest, DeltaError> {
    let manifest: Manifest =
        serde_json::from_slice(bytes).map_err(|err| DeltaError::Manifest(err.to_string()))?;
    if manifest.files.is_empty() || manifest.files.len() > MAX_FILES {
        return Err(DeltaError::Manifest(
            "it lists no files, or too many".into(),
        ));
    }
    if manifest.version.is_empty()
        || manifest.archive.is_empty()
        || manifest.version.chars().any(char::is_control)
        || manifest
            .archive
            .chars()
            .any(|c| c.is_control() || matches!(c, '/' | '\\'))
        || manifest.archive.contains("..")
    {
        return Err(DeltaError::Manifest(
            "it names no valid version or archive".into(),
        ));
    }
    let mut seen = HashSet::new();
    for file in &manifest.files {
        if !safe_path(&file.path) {
            return Err(DeltaError::Manifest(format!("unsafe path {:?}", file.path)));
        }
        if !seen.insert(file.path.to_ascii_lowercase()) {
            return Err(DeltaError::Manifest(format!(
                "{} is listed twice",
                file.path
            )));
        }
        if !is_hex_digest(&file.sha256) || file.size > MAX_FILE_BYTES {
            return Err(DeltaError::Manifest(format!("bad entry for {}", file.path)));
        }
    }
    if !manifest
        .files
        .iter()
        .any(|file| file.path.eq_ignore_ascii_case(exe_name()))
    {
        return Err(DeltaError::Manifest("it does not list the browser".into()));
    }
    Ok(manifest)
}

/// The browser's own executable, as the manifest names it.
pub fn exe_name() -> &'static str {
    if cfg!(windows) {
        "velocity.exe"
    } else {
        "velocity"
    }
}

/// The path of a manifest entry inside `dir`.
pub fn local_path(dir: &Path, path: &str) -> PathBuf {
    path.split('/')
        .fold(dir.to_path_buf(), |at, part| at.join(part))
}

/// SHA-256 of a file, streamed.
pub fn file_sha256(path: &Path) -> io::Result<String> {
    let mut file = fs::File::open(path)?;
    super::sha256_reader(&mut file)
}

/// The files of `manifest` that `dir` does not already hold as they should
/// be. A regular file (never a symlink) of the right size is hashed; anything
/// else is planned for fetch.
pub fn plan<'a>(manifest: &'a Manifest, dir: &Path) -> Vec<&'a FileEntry> {
    manifest
        .files
        .iter()
        .filter(|file| {
            if check_parents(dir, &file.path).is_err() {
                return true;
            }
            let path = local_path(dir, &file.path);
            match fs::symlink_metadata(&path) {
                Ok(meta) if meta.is_file() && meta.len() == file.size => {
                    file_sha256(&path).map_or(true, |digest| digest != file.sha256)
                }
                _ => true,
            }
        })
        .collect()
}

// ---- the ZIP the files come from ------------------------------------------

/// A file inside the release's ZIP, as its central directory describes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZipItem {
    pub name: String,
    /// 0 stored, 8 deflate: nothing else is read.
    pub method: u16,
    pub compressed_size: u64,
    pub size: u64,
    pub local_offset: u64,
}

/// How much of the end of the ZIP is fetched to find its directory: the
/// end record (22 bytes) and the longest comment a ZIP may have.
pub const TAIL_BYTES: u64 = 22 + 0xFFFF;

fn u16_at(bytes: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(bytes.get(at..at + 2)?.try_into().ok()?))
}

fn u32_at(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

/// Where the central directory is - offset and size - found in the last
/// bytes of a ZIP of `total` bytes. ZIP64 archives are not read.
pub fn central_directory(tail: &[u8], total: u64) -> Result<(u64, u64), DeltaError> {
    let bad = |why: &str| DeltaError::Archive(why.to_string());
    if tail.len() < 22 {
        return Err(bad("it is too short"));
    }
    let at = (0..=tail.len() - 22)
        .rev()
        .find(|&at| tail[at..at + 4] == [0x50, 0x4b, 0x05, 0x06])
        .ok_or_else(|| bad("its end record is missing"))?;
    let size = u64::from(u32_at(tail, at + 12).ok_or_else(|| bad("short end record"))?);
    let offset = u64::from(u32_at(tail, at + 16).ok_or_else(|| bad("short end record"))?);
    let comment_len = usize::from(u16_at(tail, at + 20).ok_or_else(|| bad("short end record"))?);
    if at
        .checked_add(22)
        .and_then(|n| n.checked_add(comment_len))
        .is_none_or(|end| end > tail.len())
    {
        return Err(bad("its end record comment is cut short"));
    }
    if size == 0xFFFF_FFFF || offset == 0xFFFF_FFFF {
        return Err(bad("ZIP64 archives are not read"));
    }
    if offset.checked_add(size).is_none_or(|end| end > total) {
        return Err(bad("its directory lies outside it"));
    }
    Ok((offset, size))
}

/// The files the central directory lists.
pub fn central_items(directory: &[u8]) -> Result<Vec<ZipItem>, DeltaError> {
    let bad = |why: &str| DeltaError::Archive(why.to_string());
    let mut items = Vec::new();
    let mut at = 0usize;
    while at.checked_add(46).is_some_and(|end| end <= directory.len()) {
        if directory[at..at + 4] != [0x50, 0x4b, 0x01, 0x02] {
            return Err(bad("a directory entry is damaged"));
        }
        let field = |offset: usize| u16_at(directory, at + offset).ok_or_else(|| bad("short"));
        let long = |offset: usize| u32_at(directory, at + offset).ok_or_else(|| bad("short"));
        let flags = field(8)?;
        let method = field(10)?;
        let compressed_size = u64::from(long(20)?);
        let size = u64::from(long(24)?);
        let name_len = usize::from(field(28)?);
        let extra_len = usize::from(field(30)?);
        let comment_len = usize::from(field(32)?);
        let local_offset = u64::from(long(42)?);
        let name_start = at
            .checked_add(46)
            .ok_or_else(|| bad("directory overflow"))?;
        let name_end = name_start
            .checked_add(name_len)
            .ok_or_else(|| bad("directory overflow"))?;
        let name = directory
            .get(name_start..name_end)
            .ok_or_else(|| bad("a name runs past the directory"))?;
        let name = String::from_utf8_lossy(name).replace('\\', "/");
        if flags & 1 != 0 {
            return Err(bad("encrypted entries are not read"));
        }
        if compressed_size == 0xFFFF_FFFF || size == 0xFFFF_FFFF || local_offset == 0xFFFF_FFFF {
            return Err(bad("ZIP64 entries are not read"));
        }
        if method == 0 && compressed_size != size {
            return Err(bad("stored entry size mismatch"));
        }
        let next = name_end
            .checked_add(extra_len)
            .and_then(|n| n.checked_add(comment_len))
            .filter(|&n| n <= directory.len())
            .ok_or_else(|| bad("directory entry runs past end"))?;
        items.push(ZipItem {
            name,
            method,
            compressed_size,
            size,
            local_offset,
        });
        at = next;
    }
    Ok(items)
}

/// How far into the bytes fetched from an entry's local header its data
/// begins.
pub fn local_data_start(header: &[u8]) -> Result<usize, DeltaError> {
    let bad = |why: &str| DeltaError::Archive(why.to_string());
    if header.get(..4) != Some(&[0x50, 0x4b, 0x03, 0x04][..]) {
        return Err(bad("a local header is missing"));
    }
    let name_len = usize::from(u16_at(header, 26).ok_or_else(|| bad("short local header"))?);
    let extra_len = usize::from(u16_at(header, 28).ok_or_else(|| bad("short local header"))?);
    30usize
        .checked_add(name_len)
        .and_then(|n| n.checked_add(extra_len))
        .ok_or_else(|| bad("local header overflow"))
}

/// How many bytes to fetch for an entry: its local header (with room for
/// a name and an extra field) and its data.
pub fn entry_fetch_len(item: &ZipItem) -> u64 {
    30u64
        .saturating_add(item.name.len() as u64)
        .saturating_add(1024)
        .saturating_add(item.compressed_size)
}

/// Unpacks one entry from the bytes fetched for it (starting at its local
/// header) and checks it against the manifest.
pub fn unpack_entry(
    item: &ZipItem,
    fetched: &[u8],
    want: &FileEntry,
) -> Result<Vec<u8>, DeltaError> {
    let start = local_data_start(fetched)?;
    let end = (start as u64)
        .checked_add(item.compressed_size)
        .ok_or_else(|| DeltaError::Archive("too large".into()))?;
    let data = fetched
        .get(start..usize::try_from(end).map_err(|_| DeltaError::Archive("too large".into()))?)
        .ok_or_else(|| DeltaError::Archive(format!("{} was cut short", item.name)))?;
    let limit = usize::try_from(want.size).unwrap_or(usize::MAX);
    let bytes = match item.method {
        0 => data.to_vec(),
        8 => miniz_oxide::inflate::decompress_to_vec_with_limit(data, limit)
            .map_err(|_| DeltaError::Archive(format!("{} could not be unpacked", item.name)))?,
        other => {
            return Err(DeltaError::Archive(format!(
                "{} is packed in a way not read ({other})",
                item.name
            )))
        }
    };
    if bytes.len() as u64 != want.size || super::sha256_hex(&bytes) != want.sha256 {
        return Err(DeltaError::Mismatch(want.path.clone()));
    }
    Ok(bytes)
}

// ---- staging and putting in place -----------------------------------------

/// What the staging folder holds, as `pending.json` says.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pending {
    pub version: String,
    pub files: Vec<FileEntry>,
}

/// Writes `bytes` to a sibling temp file, `sync_all`s it, and renames it into
/// place so a crash never leaves a truncated metadata file.
fn write_synced_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    use io::Write;
    // A competing process may also be flushing metadata. Each writer owns
    // only its own scratch file, even if publishing the result fails.
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let mut tmp_name = path.as_os_str().to_os_string();
    tmp_name.push(format!(".{}-{seq}.tmp", std::process::id()));
    let tmp = PathBuf::from(tmp_name);
    let file = fs::File::create_new(&tmp)?;
    let written = (|| -> io::Result<()> {
        let mut file = file;
        file.write_all(bytes)?;
        file.flush()?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp, path)?;
        Ok(())
    })();
    if written.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    written
}

/// Writes `bytes` to `path` and flushes to stable storage.
fn write_synced(path: &Path, bytes: &[u8]) -> io::Result<()> {
    use io::Write;
    let mut file = fs::File::create_new(path)?;
    file.write_all(bytes)?;
    file.flush()?;
    file.sync_all()
}

/// One step recorded in the on-disk apply journal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
enum JournalStep {
    MovedAside { from: String, to: String },
    Placed { path: String },
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct ApplyJournal {
    steps: Vec<JournalStep>,
}

fn safe_relative_in_dir(path: &str) -> bool {
    if path.is_empty() || path.len() > 240 || path.starts_with('/') {
        return false;
    }
    let mut count = 0usize;
    path.split('/').all(|part| {
        count += 1;
        count <= 3
            && !part.is_empty()
            && part != "."
            && part != ".."
            && !part.starts_with('.')
            && !part.ends_with('.')
            && part
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    })
}

fn relative_slash(dir: &Path, path: &Path) -> Option<String> {
    let rel = path.strip_prefix(dir).ok()?;
    let mut out = String::new();
    for (idx, comp) in rel.components().enumerate() {
        if idx > 0 {
            out.push('/');
        }
        let s = comp.as_os_str().to_str()?;
        out.push_str(s);
    }
    Some(out)
}

#[cfg(windows)]
fn is_dir_not_reparse(meta: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
    meta.file_type().is_dir() && (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0)
}

#[cfg(not(windows))]
fn is_dir_not_reparse(meta: &fs::Metadata) -> bool {
    meta.file_type().is_dir()
}

fn is_real_dir(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| is_dir_not_reparse(&meta))
}

// Paths have already passed the lexical checks. A regular leaf can
// still be reached through a junction or a symlink inside the install tree.
fn check_parents(root: &Path, relative: &str) -> io::Result<()> {
    let Some((parents, _)) = relative.rsplit_once('/') else {
        return Ok(());
    };
    let mut path = root.to_path_buf();
    for component in parents.split('/') {
        path.push(component);
        match fs::symlink_metadata(&path) {
            Ok(meta) if is_dir_not_reparse(&meta) => {}
            Ok(_) => return Err(io::Error::other("invalid update parent directory")),
            Err(err) if err.kind() == io::ErrorKind::NotFound => break,
            Err(err) => return Err(err),
        }
    }
    Ok(())
}

fn regular_metadata(path: &Path) -> io::Result<Option<fs::Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() => Ok(Some(meta)),
        Ok(_) => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "expected regular update file",
        )),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn read_metadata_file(path: &Path) -> io::Result<Vec<u8>> {
    const LIMIT: u64 = 1024 * 1024;
    let mut bytes = Vec::new();
    fs::File::open(path)?
        .take(LIMIT + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > LIMIT {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "oversized update metadata",
        ));
    }
    Ok(bytes)
}

fn require_clear_journal(dir: &Path) -> io::Result<()> {
    if regular_metadata(&dir.join(JOURNAL_FILE))?.is_some() {
        return Err(io::Error::other("previous update still needs recovery"));
    }
    Ok(())
}

/// Rolls back an interrupted delta apply if a journal file was left behind.
/// Safe to call repeatedly: missing targets or already-restored files are skipped.
pub fn recover_interrupted(dir: &Path) -> bool {
    let journal_path = dir.join(JOURNAL_FILE);
    match fs::symlink_metadata(&journal_path) {
        Ok(meta) if meta.file_type().is_file() => {}
        Ok(_) => {
            tracing::warn!(
                path = %journal_path.display(),
                "delta apply journal is not a regular file; leaving it untouched"
            );
            return false;
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => return false,
        Err(err) => {
            tracing::warn!(
                path = %journal_path.display(),
                %err,
                "could not inspect delta apply journal"
            );
            return false;
        }
    }
    let bytes = match read_metadata_file(&journal_path) {
        Ok(bytes) => bytes,
        Err(err) => {
            tracing::warn!(
                path = %journal_path.display(),
                %err,
                "could not read delta apply journal; keeping it for manual recovery"
            );
            return false;
        }
    };
    let Ok(journal) = serde_json::from_slice::<ApplyJournal>(&bytes) else {
        tracing::warn!(
            path = %journal_path.display(),
            "corrupt delta apply journal discarded without rollback"
        );
        let _ = fs::remove_file(&journal_path);
        return false;
    };
    let mut rolled_back_cleanly = true;
    if journal.steps.len() > MAX_FILES * 2 {
        tracing::warn!(
            path = %journal_path.display(),
            steps = journal.steps.len(),
            "delta apply journal exceeds step limit; leaving it for manual recovery"
        );
        return false;
    }
    // Validate all paths before replaying even the first destructive step.
    // Lexically invalid entries are already ignored by the replay loop.
    let safe = |path: &str| !safe_relative_in_dir(path) || check_parents(dir, path).is_ok();
    if journal.steps.iter().any(|step| match step {
        JournalStep::Placed { path } => !safe(path),
        JournalStep::MovedAside { from, to } => !safe(from) || !safe(to),
    }) {
        tracing::warn!("unsafe update journal path, retaining journal");
        return false;
    }
    let mut steps = journal.steps.into_iter().rev().peekable();
    while let Some(step) = steps.next() {
        match step {
            JournalStep::Placed { path } if safe_relative_in_dir(&path) => {
                // A previous rollback may have restored this file while
                // another file remained locked. Never delete it on replay.
                if let Some(JournalStep::MovedAside { from, to }) = steps.peek() {
                    if from == &path
                        && (!safe_relative_in_dir(to)
                            || !matches!(regular_metadata(&local_path(dir, to)), Ok(Some(_))))
                    {
                        continue;
                    }
                }
                let full = local_path(dir, &path);
                if let Err(err) = fs::remove_file(&full) {
                    if err.kind() != io::ErrorKind::NotFound {
                        rolled_back_cleanly = false;
                    }
                }
            }
            JournalStep::MovedAside { from, to }
                if safe_relative_in_dir(&from) && safe_relative_in_dir(&to) =>
            {
                let from_path = local_path(dir, &from);
                let to_path = local_path(dir, &to);
                match (regular_metadata(&to_path), regular_metadata(&from_path)) {
                    (Ok(Some(_)), Ok(None)) => {
                        if fs::rename(&to_path, &from_path).is_err() {
                            rolled_back_cleanly = false;
                        }
                    }
                    (Ok(None), Ok(Some(_))) => {} // already restored or never moved
                    _ => rolled_back_cleanly = false,
                }
            }
            _ => {}
        }
    }
    if rolled_back_cleanly {
        fs::remove_file(&journal_path).is_ok()
    } else {
        tracing::warn!(
            path = %journal_path.display(),
            "delta apply journal rollback was incomplete; keeping journal and .velocity-old backups"
        );
        false
    }
}

/// Removes the staging directory if present (best effort).
pub fn discard_staging(dir: &Path) {
    if require_clear_journal(dir).is_err() {
        return;
    }
    let staging = dir.join(STAGING_DIR);
    if is_real_dir(&staging) {
        let _ = fs::remove_dir_all(&staging);
    }
}

/// Whether `err` looks like a transient file-lock / sharing violation (e.g.
/// an exiting browser process still holding a DLL) rather than a corrupt update.
pub fn is_transient_lock_error(err: &DeltaError) -> bool {
    let DeltaError::Io(msg) = err else {
        return false;
    };
    let lower = msg.to_ascii_lowercase();
    lower.contains("os error 32")
        || lower.contains("os error 33")
        || lower.contains("os error 5")
        || lower.contains("sharing violation")
        || lower.contains("lock violation")
        || lower.contains("being used by another process")
        || lower.contains("permission denied")
        || lower.contains("access is denied")
}

/// Writes the fetched files into `dir`'s staging folder, with the list of
/// them, ready for [`apply_pending`]. Anything staged before is replaced.
pub fn stage(
    dir: &Path,
    version: &str,
    files: &[(FileEntry, Vec<u8>)],
) -> Result<PathBuf, DeltaError> {
    require_clear_journal(dir)?;
    if version.is_empty() || version.chars().any(char::is_control) {
        return Err(DeltaError::Manifest("invalid version".into()));
    }
    let staging = dir.join(STAGING_DIR);
    match fs::symlink_metadata(&staging) {
        Ok(meta) if meta.is_dir() => fs::remove_dir_all(&staging)?,
        Ok(_) => return Err(DeltaError::Io("staging path is not a directory".into())),
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => return Err(err.into()),
    }
    let staging_files = staging.join("files");
    fs::create_dir(&staging)?;
    fs::create_dir(&staging_files)?;
    let written = (|| -> Result<(), DeltaError> {
        for (entry, bytes) in files {
            if !safe_path(&entry.path) {
                return Err(DeltaError::Manifest(format!(
                    "unsafe path {:?}",
                    entry.path
                )));
            }
            if entry.size > MAX_FILE_BYTES || entry.size != bytes.len() as u64 {
                return Err(DeltaError::Mismatch(entry.path.clone()));
            }
            check_parents(&staging_files, &entry.path)?;
            let path = local_path(&staging_files, &entry.path);
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)?;
            }
            write_synced(&path, bytes)?;
            // What is on disk, not what was meant to be.
            if file_sha256(&path)? != entry.sha256 {
                return Err(DeltaError::Mismatch(entry.path.clone()));
            }
        }
        let pending = Pending {
            version: version.to_string(),
            files: files.iter().map(|(entry, _)| entry.clone()).collect(),
        };
        let json =
            serde_json::to_vec_pretty(&pending).map_err(|err| DeltaError::Io(err.to_string()))?;
        write_synced_atomic(&staging.join(PENDING_FILE), &json)?;
        Ok(())
    })();
    if let Err(err) = written {
        let _ = fs::remove_dir_all(&staging);
        return Err(err);
    }
    Ok(staging)
}

/// The update waiting in `dir`'s staging folder, if there is a complete one.
pub fn pending(dir: &Path) -> Option<Pending> {
    read_pending(dir).ok().flatten()
}

// Do not treat unreadable metadata as evidence of disposable staging.
fn read_pending(dir: &Path) -> io::Result<Option<Pending>> {
    let staging = dir.join(STAGING_DIR);
    if !is_real_dir(&staging) {
        return Ok(None);
    }
    let pending_path = staging.join(PENDING_FILE);
    if regular_metadata(&pending_path)?.is_none() {
        return Ok(None);
    }
    let bytes = read_metadata_file(&pending_path)?;
    let Ok(pending) = serde_json::from_slice::<Pending>(&bytes) else {
        return Ok(None);
    };
    let valid_version =
        !pending.version.is_empty() && !pending.version.chars().any(char::is_control);
    let mut seen = HashSet::new();
    Ok((valid_version
        && !pending.files.is_empty()
        && pending.files.len() <= MAX_FILES
        && pending.files.iter().all(|file| {
            safe_path(&file.path)
                && file.size <= MAX_FILE_BYTES
                && is_hex_digest(&file.sha256)
                && seen.insert(file.path.to_ascii_lowercase())
        }))
    .then_some(pending))
}

/// Upper bound on numbered `.velocity-old` sidecar names before giving up.
const MAX_OLD_COPIES: u32 = 1024;

/// A name, next to `path`, that nothing has yet.
fn free_old_name(path: &Path) -> io::Result<PathBuf> {
    free_old_name_with_limit(path, MAX_OLD_COPIES)
}

fn free_old_name_with_limit(path: &Path, limit: u32) -> io::Result<PathBuf> {
    let base = path.as_os_str().to_os_string();
    let mut candidate = PathBuf::from({
        let mut name = base.clone();
        name.push(OLD_SUFFIX);
        name
    });
    let mut n = 1u32;
    while match candidate.symlink_metadata() {
        Ok(_) => true,
        Err(e) if e.kind() == io::ErrorKind::NotFound => false,
        Err(e) => return Err(e),
    } {
        // An old copy still in use from an earlier update: try to remove it,
        // and if it cannot be, take another name.
        if fs::remove_file(&candidate).is_ok() {
            break;
        }
        if n > limit {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!("too many old backup files next to {}", path.display()),
            ));
        }
        let mut name = base.clone();
        name.push(format!(".{n}{OLD_SUFFIX}"));
        candidate = PathBuf::from(name);
        n += 1;
    }
    Ok(candidate)
}

/// One step done while putting files in place, to undo it if a later one
/// fails.
enum Done {
    /// The old file was moved from `.0` to `.1`.
    MovedAside(PathBuf, PathBuf),
    /// A new file was moved in at this path.
    Placed(PathBuf),
}

fn undo(done: Vec<Done>) -> bool {
    let mut clean = true;
    for step in done.into_iter().rev() {
        match step {
            Done::Placed(path) => {
                if let Err(err) = fs::remove_file(&path) {
                    if err.kind() != io::ErrorKind::NotFound {
                        clean = false;
                    }
                }
            }
            Done::MovedAside(from, to) => {
                if let Err(err) = fs::rename(&to, &from) {
                    if err.kind() != io::ErrorKind::NotFound {
                        clean = false;
                    }
                }
            }
        }
    }
    clean
}

/// Puts the staged files of `dir` in place: each one checked once more,
/// the file it replaces renamed aside, the new one moved in. If any step
/// fails, all of them are undone and the error returned. The staging folder
/// is retained if rollback still needs recovery. Returns the installed version.
pub fn apply_pending(dir: &Path) -> Result<Option<String>, DeltaError> {
    let _ = recover_interrupted(dir);
    require_clear_journal(dir)?;
    let staging = dir.join(STAGING_DIR);
    let Some(pending) = read_pending(dir)? else {
        if is_real_dir(&staging) {
            let _ = fs::remove_dir_all(&staging);
        }
        return Ok(None);
    };
    let result = apply_files(dir, &staging, &pending);
    if !matches!(result, Err(DeltaError::Io(_))) && require_clear_journal(dir).is_ok() {
        let _ = fs::remove_dir_all(&staging);
    }
    result.map(|()| Some(pending.version))
}

fn persist_journal(journal_path: &Path, journal: &ApplyJournal) -> io::Result<()> {
    let json = serde_json::to_vec(journal)
        .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
    write_synced_atomic(journal_path, &json)
}

fn apply_files(dir: &Path, staging: &Path, pending: &Pending) -> Result<(), DeltaError> {
    // Everything is checked before anything is touched.
    let staging_files = staging.join("files");
    if !is_real_dir(&staging_files) {
        return Err(DeltaError::Io("expected staged files directory".into()));
    }
    for file in &pending.files {
        check_parents(&staging_files, &file.path)?;
        check_parents(dir, &file.path)?;
        let staged = local_path(&staging_files, &file.path);
        let meta = fs::symlink_metadata(&staged)?;
        if !meta.file_type().is_file()
            || meta.len() != file.size
            || file_sha256(&staged)? != file.sha256
        {
            return Err(DeltaError::Mismatch(file.path.clone()));
        }
    }
    let journal_path = dir.join(JOURNAL_FILE);
    let mut journal = ApplyJournal::default();
    let mut done = Vec::new();
    for file in &pending.files {
        let staged = local_path(&staging_files, &file.path);
        let target = local_path(dir, &file.path);
        let step = (|| -> io::Result<()> {
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)?;
            }
            if regular_metadata(&target)?.is_some() {
                let aside = free_old_name(&target)?;
                let to = relative_slash(dir, &aside)
                    .filter(|name| safe_relative_in_dir(name))
                    .ok_or_else(|| io::Error::other("invalid update backup path"))?;
                journal.steps.push(JournalStep::MovedAside {
                    from: file.path.clone(),
                    to,
                });
                persist_journal(&journal_path, &journal)?;
                if let Err(err) = fs::rename(&target, &aside) {
                    // Rename never happened: drop the unapplied intent before undo.
                    journal.steps.pop();
                    return Err(err);
                }
                done.push(Done::MovedAside(target.clone(), aside));
            }
            // Persist placement intent before changing the directory.
            journal.steps.push(JournalStep::Placed {
                path: file.path.clone(),
            });
            persist_journal(&journal_path, &journal)?;
            fs::rename(&staged, &target)?;
            done.push(Done::Placed(target.clone()));
            Ok(())
        })();
        if let Err(err) = step {
            if undo(done) {
                let _ = fs::remove_file(&journal_path);
            } else {
                tracing::warn!(
                    journal = %journal_path.display(),
                    "delta rollback was incomplete; keeping apply journal for next startup"
                );
            }
            return Err(DeltaError::Io(format!("{}: {err}", file.path)));
        }
    }
    // Journal removal commits the update. A leftover journal would
    // otherwise silently revert an update reported as successful.
    if let Err(err) = fs::remove_file(&journal_path) {
        if undo(done) {
            let _ = fs::remove_file(&journal_path);
        }
        return Err(err.into());
    }
    Ok(())
}

/// Removes what earlier updates left: rolls back any interrupted journal,
/// removes old files renamed aside (up to depth 3, matching [`safe_path`]),
/// and drops an incomplete staging folder while leaving a valid pending update
/// untouched.
pub fn cleanup(dir: &Path) {
    let _ = recover_interrupted(dir);
    if require_clear_journal(dir).is_err() {
        // Never remove `.velocity-old` backups or staging while an unrecovered
        // journal still references them for rollback.
        tracing::warn!(
            dir = %dir.display(),
            "skipping delta cleanup while unrecovered apply journal remains"
        );
        return;
    }
    let staging = dir.join(STAGING_DIR);
    if is_real_dir(&staging) && matches!(read_pending(dir), Ok(None)) {
        let _ = fs::remove_dir_all(&staging);
    }
    let mut stack: Vec<(PathBuf, usize)> = vec![(dir.to_path_buf(), 0)];
    while let Some((folder, depth)) = stack.pop() {
        let Ok(entries) = fs::read_dir(&folder) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let lossy = name.to_string_lossy();
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                if depth < 3 && !lossy.starts_with('.') {
                    stack.push((entry.path(), depth + 1));
                }
            } else if lossy.ends_with(OLD_SUFFIX) {
                let _ = fs::remove_file(entry.path());
            }
        }
    }
}

/// Records that putting `version` in place failed here.
pub fn mark_failed(dir: &Path, version: &str) {
    let _ = write_synced_atomic(&dir.join(FAILED_MARKER), version.as_bytes());
}

/// Did putting `version` in place fail here before? Then it is installed
/// with the installer instead.
pub fn failed_before(dir: &Path, version: &str) -> bool {
    let mut text = String::new();
    fs::File::open(dir.join(FAILED_MARKER))
        .and_then(|mut file| file.read_to_string(&mut text))
        .is_ok()
        && text.trim() == version
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::extensions::zip::testkit::{archive, File};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> TempDir {
            let dir = std::env::temp_dir().join(format!(
                "velocity-delta-{name}-{}-{:?}",
                std::process::id(),
                std::thread::current().id()
            ));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            TempDir(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn entry(path: &str, bytes: &[u8]) -> FileEntry {
        FileEntry {
            path: path.into(),
            size: bytes.len() as u64,
            sha256: crate::update::sha256_hex(bytes),
        }
    }

    fn manifest(files: Vec<FileEntry>) -> Manifest {
        Manifest {
            version: "9.9.9".into(),
            archive: "VelocityBrowser-9.9.9-windows-x64.zip".into(),
            files,
        }
    }

    #[test]
    fn only_plain_relative_paths_are_safe() {
        for good in ["velocity.exe", "locales/ru.pak", "LICENSES-THIRD-PARTY.txt"] {
            assert!(safe_path(good), "{good}");
        }
        for bad in [
            "",
            "/etc/passwd",
            "../velocity.exe",
            "locales/../../x",
            "a//b",
            "C:\\Windows\\x.dll",
            "c:/x",
            ".velocity-update/x",
            "velocity.exe.velocity-old",
            "a/b/c/d",
            "con.",
            "CON",
            "nul.dll",
            "com1.txt",
            "name with space.dll",
        ] {
            assert!(!safe_path(bad), "{bad}");
        }
    }

    #[test]
    fn a_manifest_is_checked_before_it_is_used() {
        let good = manifest(vec![
            entry(exe_name(), b"exe"),
            entry("locales/ru.pak", b"ru"),
        ]);
        let json = serde_json::to_vec(&good).unwrap();
        assert_eq!(parse_manifest(&json).unwrap(), good);

        let mut twice = good.clone();
        twice.files.push(entry("LOCALES/ru.pak", b"x"));
        assert!(parse_manifest(&serde_json::to_vec(&twice).unwrap()).is_err());

        let mut escaping = good.clone();
        escaping.files.push(entry("../evil.dll", b"x"));
        assert!(parse_manifest(&serde_json::to_vec(&escaping).unwrap()).is_err());

        let mut bad_digest = good.clone();
        bad_digest.files[1].sha256 = "ABC".into();
        assert!(parse_manifest(&serde_json::to_vec(&bad_digest).unwrap()).is_err());

        let no_browser = manifest(vec![entry("locales/ru.pak", b"ru")]);
        assert!(parse_manifest(&serde_json::to_vec(&no_browser).unwrap()).is_err());
        assert!(parse_manifest(b"not json").is_err());
    }

    #[test]
    fn only_the_files_that_differ_are_planned() {
        let dir = TempDir::new("plan");
        fs::write(dir.0.join(exe_name()), b"old exe").unwrap();
        fs::create_dir_all(dir.0.join("locales")).unwrap();
        fs::write(dir.0.join("locales/ru.pak"), b"ru").unwrap();
        // The same size, other bytes.
        fs::write(dir.0.join("libcef.dll"), b"CEF!").unwrap();
        let wanted = manifest(vec![
            entry(exe_name(), b"new exe"),
            entry("locales/ru.pak", b"ru"),
            entry("libcef.dll", b"cef!"),
            entry("locales/uk.pak", b"uk"),
        ]);
        let planned: Vec<&str> = plan(&wanted, &dir.0)
            .into_iter()
            .map(|file| file.path.as_str())
            .collect();
        assert_eq!(planned, vec![exe_name(), "libcef.dll", "locales/uk.pak"]);
    }

    /// The bytes of `zip` that a client would fetch for `item`.
    fn fetched_for<'a>(zip: &'a [u8], item: &ZipItem) -> &'a [u8] {
        let start = item.local_offset as usize;
        let end = (start as u64 + entry_fetch_len(item)).min(zip.len() as u64) as usize;
        &zip[start..end]
    }

    #[test]
    fn files_are_found_and_unpacked_from_the_zip_by_its_directory() {
        let exe = b"the new browser, the new browser, the new browser".repeat(50);
        let zip = archive(&[
            File::new("velocity.exe", &exe),
            File::stored("locales/ru.pak", b"ru pak"),
        ]);
        let total = zip.len() as u64;
        let tail_start = total.saturating_sub(TAIL_BYTES) as usize;
        let (offset, size) = central_directory(&zip[tail_start..], total).unwrap();
        let items = central_items(&zip[offset as usize..(offset + size) as usize]).unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].name, "velocity.exe");
        assert_eq!(items[0].method, 8);
        assert_eq!(items[1].method, 0);

        let want = entry("velocity.exe", &exe);
        let bytes = unpack_entry(&items[0], fetched_for(&zip, &items[0]), &want).unwrap();
        assert_eq!(bytes, exe);
        let want_ru = entry("locales/ru.pak", b"ru pak");
        let ru = unpack_entry(&items[1], fetched_for(&zip, &items[1]), &want_ru).unwrap();
        assert_eq!(ru, b"ru pak");

        // Other bytes than the manifest's are refused.
        let wrong = entry("velocity.exe", &vec![b'x'; exe.len()]);
        assert!(matches!(
            unpack_entry(&items[0], fetched_for(&zip, &items[0]), &wrong),
            Err(DeltaError::Mismatch(_))
        ));
        // And other sizes: unpacking stops at the size the manifest gives.
        let shorter = entry("velocity.exe", b"something else");
        assert!(unpack_entry(&items[0], fetched_for(&zip, &items[0]), &shorter).is_err());
        // As is a fetch cut short.
        let cut = &fetched_for(&zip, &items[0])[..40];
        assert!(unpack_entry(&items[0], cut, &want).is_err());
    }

    #[test]
    fn a_damaged_zip_end_is_refused() {
        assert!(central_directory(b"short", 5).is_err());
        assert!(central_directory(&[0u8; 100], 100).is_err());
        // An end record pointing past the file.
        let mut end = vec![0x50, 0x4b, 0x05, 0x06];
        end.extend_from_slice(&[0; 8]);
        end.extend_from_slice(&100u32.to_le_bytes());
        end.extend_from_slice(&50u32.to_le_bytes());
        end.extend_from_slice(&[0; 2]);
        assert!(central_directory(&end, 120).is_err());
        assert!(central_directory(&end, 200).is_ok());
        assert!(
            central_items(b"PK\x01\x03 garbage that is long enough to be read as an entry")
                .is_err()
        );
    }

    #[test]
    fn staged_files_are_put_in_place_and_the_old_ones_set_aside() {
        let dir = TempDir::new("apply");
        fs::write(dir.0.join(exe_name()), b"old exe").unwrap();
        fs::write(dir.0.join("keep.dll"), b"untouched").unwrap();
        let files = vec![
            (entry(exe_name(), b"new exe"), b"new exe".to_vec()),
            (entry("locales/uk.pak", b"uk"), b"uk".to_vec()),
        ];
        stage(&dir.0, "9.9.9", &files).unwrap();
        assert!(pending(&dir.0).is_some());

        assert_eq!(apply_pending(&dir.0).unwrap(), Some("9.9.9".into()));
        assert_eq!(fs::read(dir.0.join(exe_name())).unwrap(), b"new exe");
        assert_eq!(fs::read(dir.0.join("locales/uk.pak")).unwrap(), b"uk");
        assert_eq!(fs::read(dir.0.join("keep.dll")).unwrap(), b"untouched");
        let aside = dir.0.join(format!("{}{OLD_SUFFIX}", exe_name()));
        assert_eq!(fs::read(&aside).unwrap(), b"old exe");
        assert!(!dir.0.join(STAGING_DIR).exists());

        // Nothing waiting: nothing done.
        assert_eq!(apply_pending(&dir.0).unwrap(), None);
        cleanup(&dir.0);
        assert!(!aside.exists());
        assert_eq!(fs::read(dir.0.join(exe_name())).unwrap(), b"new exe");
    }

    #[test]
    fn a_staged_file_changed_since_is_not_put_in_place() {
        let dir = TempDir::new("tampered");
        fs::write(dir.0.join(exe_name()), b"old exe").unwrap();
        fs::write(dir.0.join("a.dll"), b"old a").unwrap();
        let files = vec![
            (entry("a.dll", b"new a"), b"new a".to_vec()),
            (entry(exe_name(), b"new exe"), b"new exe".to_vec()),
        ];
        let staging = stage(&dir.0, "9.9.9", &files).unwrap();
        fs::write(staging.join("files").join(exe_name()), b"NEW EXE").unwrap();
        assert!(matches!(
            apply_pending(&dir.0),
            Err(DeltaError::Mismatch(_))
        ));
        // Nothing was touched, and the staging folder is gone.
        assert_eq!(fs::read(dir.0.join(exe_name())).unwrap(), b"old exe");
        assert_eq!(fs::read(dir.0.join("a.dll")).unwrap(), b"old a");
        assert!(!staging.exists());
    }

    #[test]
    fn a_failure_halfway_undoes_every_step() {
        let dir = TempDir::new("undo");
        fs::write(dir.0.join(exe_name()), b"old exe").unwrap();
        fs::write(dir.0.join("a.dll"), b"old a").unwrap();
        let files = vec![
            (entry("a.dll", b"new a"), b"new a".to_vec()),
            (entry("sub/b.dll", b"new b"), b"new b".to_vec()),
        ];
        stage(&dir.0, "9.9.9", &files).unwrap();
        // A file where the folder for the second one must be: its step fails.
        fs::write(dir.0.join("sub"), b"in the way").unwrap();
        assert!(apply_pending(&dir.0).is_err());
        assert_eq!(fs::read(dir.0.join("a.dll")).unwrap(), b"old a");
        assert!(!dir.0.join(format!("a.dll{OLD_SUFFIX}")).exists());
        assert_eq!(fs::read(dir.0.join("sub")).unwrap(), b"in the way");
    }

    #[test]
    fn an_old_copy_left_from_before_does_not_stop_the_next_update() {
        let dir = TempDir::new("again");
        fs::write(dir.0.join("a.dll"), b"v2").unwrap();
        fs::write(dir.0.join(format!("a.dll{OLD_SUFFIX}")), b"v1").unwrap();
        stage(&dir.0, "3", &[(entry("a.dll", b"v3"), b"v3".to_vec())]).unwrap();
        apply_pending(&dir.0).unwrap();
        assert_eq!(fs::read(dir.0.join("a.dll")).unwrap(), b"v3");
    }

    #[test]
    fn a_failed_version_is_remembered() {
        let dir = TempDir::new("failed");
        assert!(!failed_before(&dir.0, "1.2.3"));
        mark_failed(&dir.0, "1.2.3");
        assert!(failed_before(&dir.0, "1.2.3"));
        assert!(!failed_before(&dir.0, "1.2.4"));
    }

    #[test]
    fn unpack_entry_rejects_overflowing_compressed_size() {
        let mut header = vec![0u8; 30];
        header[..4].copy_from_slice(&[0x50, 0x4b, 0x03, 0x04]);
        let item = ZipItem {
            name: "a.dll".into(),
            method: 0,
            compressed_size: u64::MAX,
            size: 1,
            local_offset: 0,
        };
        let want = entry("a.dll", b"x");
        assert!(matches!(
            unpack_entry(&item, &header, &want),
            Err(DeltaError::Archive(_))
        ));
    }

    #[test]
    fn journal_replay_after_partial_rollback_keeps_restored_files() {
        let dir = TempDir::new("replay-after-lock");
        let target = dir.0.join("a.dll");
        let backup = dir.0.join("a.dll.velocity-old");
        let blocker = dir.0.join("locked.dll");
        fs::write(&target, b"new").unwrap();
        fs::write(&backup, b"old").unwrap();
        fs::create_dir(&blocker).unwrap();
        let journal = ApplyJournal {
            steps: vec![
                JournalStep::Placed {
                    path: "locked.dll".into(),
                },
                JournalStep::MovedAside {
                    from: "a.dll".into(),
                    to: "a.dll.velocity-old".into(),
                },
                JournalStep::Placed {
                    path: "a.dll".into(),
                },
            ],
        };
        persist_journal(&dir.0.join(JOURNAL_FILE), &journal).unwrap();
        assert!(!recover_interrupted(&dir.0));
        assert_eq!(fs::read(&target).unwrap(), b"old");
        assert!(apply_pending(&dir.0).is_err());
        fs::remove_dir(blocker).unwrap();
        assert!(recover_interrupted(&dir.0));
        assert_eq!(fs::read(target).unwrap(), b"old");
    }

    #[test]
    fn recover_interrupted_rolls_back_moved_and_placed_files() {
        let dir = TempDir::new("journal-recover");
        let exe_aside = dir.0.join(format!("{}{OLD_SUFFIX}", exe_name()));
        let new_extra = dir.0.join("locales/uk.pak");
        fs::create_dir_all(new_extra.parent().unwrap()).unwrap();
        fs::write(&exe_aside, b"original exe").unwrap();
        fs::write(&new_extra, b"partial new pak").unwrap();

        let journal = ApplyJournal {
            steps: vec![
                JournalStep::MovedAside {
                    from: exe_name().into(),
                    to: format!("{}{OLD_SUFFIX}", exe_name()),
                },
                JournalStep::Placed {
                    path: "locales/uk.pak".into(),
                },
            ],
        };
        write_synced_atomic(
            &dir.0.join(JOURNAL_FILE),
            &serde_json::to_vec(&journal).unwrap(),
        )
        .unwrap();

        assert!(recover_interrupted(&dir.0));
        assert_eq!(fs::read(dir.0.join(exe_name())).unwrap(), b"original exe");
        assert!(!exe_aside.exists());
        assert!(!new_extra.exists());
        assert!(!dir.0.join(JOURNAL_FILE).exists());
        assert!(!recover_interrupted(&dir.0));
    }

    #[test]
    fn corrupt_journal_is_discarded_and_returns_false() {
        let dir = TempDir::new("corrupt-journal");
        let journal = dir.0.join(JOURNAL_FILE);
        fs::write(&journal, b"{not valid json").unwrap();
        assert!(!recover_interrupted(&dir.0));
        assert!(!journal.exists());
    }

    #[test]
    fn undo_reports_clean_and_incomplete_rollback() {
        let dir = TempDir::new("undo-status");
        let original = dir.0.join("a.dll");
        let moved = dir.0.join("a.dll.velocity-old");
        let placed = dir.0.join("b.dll");
        fs::write(&moved, b"old").unwrap();
        fs::write(&placed, b"new").unwrap();
        assert!(undo(vec![
            Done::MovedAside(original.clone(), moved.clone()),
            Done::Placed(placed.clone()),
        ]));
        assert_eq!(fs::read(&original).unwrap(), b"old");
        assert!(!placed.exists());

        // Missing `.velocity-old` is treated as already gone (NotFound), while
        // a directory blocking `remove_file` on `Placed` marks rollback incomplete.
        let blocker = dir.0.join("blocker");
        fs::create_dir(&blocker).unwrap();
        assert!(!undo(vec![Done::Placed(blocker)]));
    }

    #[test]
    fn cleanup_removes_deep_old_files_and_incomplete_staging_only() {
        let dir = TempDir::new("cleanup-deep");
        let deep = dir.0.join("a/b");
        fs::create_dir_all(&deep).unwrap();
        let old_deep = deep.join(format!("x.dll{OLD_SUFFIX}"));
        fs::write(&old_deep, b"old").unwrap();

        // Incomplete staging folder (no pending.json) is removed.
        let staging = dir.0.join(STAGING_DIR);
        fs::create_dir_all(staging.join("files")).unwrap();
        fs::write(staging.join("pending.json.tmp"), b"{partial").unwrap();
        cleanup(&dir.0);
        assert!(!old_deep.exists());
        assert!(!staging.exists());

        // Valid staged pending update is preserved.
        stage(
            &dir.0,
            "9.9.9",
            &[(entry(exe_name(), b"new exe"), b"new exe".to_vec())],
        )
        .unwrap();
        assert!(!staging.join("pending.json.tmp").exists());
        cleanup(&dir.0);
        assert!(pending(&dir.0).is_some());
    }

    #[test]
    fn transient_lock_error_detection_matches_sharing_and_access_errors() {
        assert!(is_transient_lock_error(&DeltaError::Io(
            "velocity.exe: The process cannot access the file (os error 32)".into()
        )));
        assert!(is_transient_lock_error(&DeltaError::Io(
            "libcef.dll: permission denied".into()
        )));
        assert!(!is_transient_lock_error(&DeltaError::Mismatch(
            "velocity.exe".into()
        )));
        assert!(!is_transient_lock_error(&DeltaError::Io(
            "velocity.exe: no space left on device".into()
        )));
    }

    #[test]
    fn cleanup_preserves_old_backups_when_journal_rollback_is_incomplete() {
        let dir = TempDir::new("journal-keep-backups");
        let backup = dir.0.join(format!("a.dll{OLD_SUFFIX}"));
        let target_dir = dir.0.join("a.dll");
        // Put a directory at `a.dll` so `recover_interrupted` cannot restore
        // `a.dll.velocity-old` cleanly and leaves the journal in place.
        fs::write(&backup, b"original").unwrap();
        fs::create_dir(&target_dir).unwrap();
        let journal = ApplyJournal {
            steps: vec![JournalStep::Placed {
                path: "a.dll".into(),
            }],
        };
        let journal_path = dir.0.join(JOURNAL_FILE);
        write_synced_atomic(&journal_path, &serde_json::to_vec(&journal).unwrap()).unwrap();

        assert!(!recover_interrupted(&dir.0));
        assert!(journal_path.exists());
        cleanup(&dir.0);
        assert!(journal_path.exists());
        assert_eq!(fs::read(&backup).unwrap(), b"original");
    }

    #[test]
    fn free_old_name_skips_unremovable_entries_and_enforces_limit() {
        let dir = TempDir::new("free-old-limit");
        let target = dir.0.join("x.dll");
        let first = dir.0.join(format!("x.dll{OLD_SUFFIX}"));
        let second = dir.0.join(format!("x.dll.1{OLD_SUFFIX}"));
        fs::create_dir(&first).unwrap();
        assert_eq!(free_old_name_with_limit(&target, 2).unwrap(), second);
        fs::create_dir(&second).unwrap();
        assert!(matches!(
            free_old_name_with_limit(&target, 1),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists
        ));
    }

    #[test]
    fn central_items_rejects_mismatched_stored_size_and_truncated_extra() {
        let mut entry_bytes = vec![0u8; 46];
        entry_bytes[..4].copy_from_slice(&[0x50, 0x4b, 0x01, 0x02]);
        // method=0 (stored)
        entry_bytes[10..12].copy_from_slice(&0u16.to_le_bytes());
        // compressed_size=5, size=6 -> mismatch
        entry_bytes[20..24].copy_from_slice(&5u32.to_le_bytes());
        entry_bytes[24..28].copy_from_slice(&6u32.to_le_bytes());
        entry_bytes[28..30].copy_from_slice(&1u16.to_le_bytes());
        entry_bytes.push(b'a');
        assert!(matches!(
            central_items(&entry_bytes),
            Err(DeltaError::Archive(_))
        ));

        // matching sizes but extra_len runs past directory
        entry_bytes[24..28].copy_from_slice(&5u32.to_le_bytes());
        entry_bytes[30..32].copy_from_slice(&100u16.to_le_bytes());
        assert!(matches!(
            central_items(&entry_bytes),
            Err(DeltaError::Archive(_))
        ));

        assert_eq!(
            entry_fetch_len(&ZipItem {
                name: "a".into(),
                method: 0,
                compressed_size: u64::MAX,
                size: u64::MAX,
                local_offset: 0,
            }),
            u64::MAX
        );
    }

    #[test]
    fn parse_manifest_enforces_max_files_and_max_file_bytes() {
        let mut too_many = Vec::with_capacity(MAX_FILES + 1);
        too_many.push(entry(exe_name(), b"e"));
        for i in 0..MAX_FILES {
            too_many.push(entry(&format!("f{i}.dll"), b"x"));
        }
        let m = manifest(too_many);
        assert!(matches!(
            parse_manifest(&serde_json::to_vec(&m).unwrap()),
            Err(DeltaError::Manifest(_))
        ));

        let mut huge = entry(exe_name(), b"e");
        huge.size = MAX_FILE_BYTES + 1;
        let m = manifest(vec![huge]);
        assert!(matches!(
            parse_manifest(&serde_json::to_vec(&m).unwrap()),
            Err(DeltaError::Manifest(_))
        ));

        let mut bad_archive = manifest(vec![entry(exe_name(), b"e")]);
        bad_archive.archive = "../evil.zip".into();
        assert!(matches!(
            parse_manifest(&serde_json::to_vec(&bad_archive).unwrap()),
            Err(DeltaError::Manifest(_))
        ));
    }

    #[cfg(unix)]
    #[test]
    fn plan_treats_symlink_as_needing_replacement() {
        let dir = TempDir::new("plan-symlink");
        let real = dir.0.join("real.exe");
        fs::write(&real, b"real bytes").unwrap();
        let link = dir.0.join(exe_name());
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let m = manifest(vec![entry(exe_name(), b"real bytes")]);
        assert_eq!(plan(&m, &dir.0).len(), 1);
    }

    #[test]
    fn central_directory_rejects_truncated_comment_and_zip64() {
        let mut end = vec![0x50, 0x4b, 0x05, 0x06];
        end.extend_from_slice(&[0; 8]);
        end.extend_from_slice(&16u32.to_le_bytes()); // size
        end.extend_from_slice(&0u32.to_le_bytes()); // offset
        end.extend_from_slice(&10u16.to_le_bytes()); // comment claims 10 bytes, 0 present
        assert!(matches!(
            central_directory(&end, 64),
            Err(DeltaError::Archive(_))
        ));
        // Providing the full comment succeeds.
        end.extend_from_slice(&[b'c'; 10]);
        assert_eq!(central_directory(&end, 64).unwrap(), (0, 16));

        // ZIP64 sentinel offset is rejected.
        let mut zip64 = vec![0x50, 0x4b, 0x05, 0x06];
        zip64.extend_from_slice(&[0; 8]);
        zip64.extend_from_slice(&16u32.to_le_bytes());
        zip64.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
        zip64.extend_from_slice(&[0; 2]);
        assert!(matches!(
            central_directory(&zip64, u64::MAX),
            Err(DeltaError::Archive(_))
        ));
    }

    #[test]
    fn central_items_rejects_encrypted_and_zip64_entries() {
        let mut encrypted = vec![0u8; 46];
        encrypted[..4].copy_from_slice(&[0x50, 0x4b, 0x01, 0x02]);
        encrypted[8..10].copy_from_slice(&1u16.to_le_bytes()); // encrypted bit
        encrypted[28..30].copy_from_slice(&1u16.to_le_bytes());
        encrypted.push(b'a');
        assert!(matches!(
            central_items(&encrypted),
            Err(DeltaError::Archive(_))
        ));

        let mut zip64 = vec![0u8; 46];
        zip64[..4].copy_from_slice(&[0x50, 0x4b, 0x01, 0x02]);
        zip64[20..24].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
        zip64[28..30].copy_from_slice(&1u16.to_le_bytes());
        zip64.push(b'a');
        assert!(matches!(central_items(&zip64), Err(DeltaError::Archive(_))));
    }

    #[test]
    fn local_data_start_and_unpack_reject_bad_headers_and_methods() {
        assert!(matches!(
            local_data_start(b"not a header"),
            Err(DeltaError::Archive(_))
        ));
        let mut short_hdr = vec![0u8; 29];
        short_hdr[..4].copy_from_slice(&[0x50, 0x4b, 0x03, 0x04]);
        assert!(matches!(
            local_data_start(&short_hdr),
            Err(DeltaError::Archive(_))
        ));

        let mut hdr = vec![0u8; 30];
        hdr[..4].copy_from_slice(&[0x50, 0x4b, 0x03, 0x04]);
        hdr.push(b'x');
        let item = ZipItem {
            name: "a.dll".into(),
            method: 99,
            compressed_size: 1,
            size: 1,
            local_offset: 0,
        };
        assert!(matches!(
            unpack_entry(&item, &hdr, &entry("a.dll", b"x")),
            Err(DeltaError::Archive(_))
        ));
    }

    #[test]
    fn stage_rejects_bad_version_unsafe_path_and_digest_mismatch_cleaning_up() {
        let dir = TempDir::new("stage-errors");
        let staging = dir.0.join(STAGING_DIR);

        assert!(matches!(
            stage(&dir.0, "", &[]),
            Err(DeltaError::Manifest(_))
        ));
        assert!(matches!(
            stage(&dir.0, "1.0\n", &[]),
            Err(DeltaError::Manifest(_))
        ));
        assert!(!staging.exists());

        let traversal = vec![(entry("../escape.dll", b"x"), b"x".to_vec())];
        assert!(matches!(
            stage(&dir.0, "1.0.0", &traversal),
            Err(DeltaError::Manifest(_))
        ));
        assert!(!staging.exists());

        let mismatch = vec![(entry("a.dll", b"expected"), b"actual".to_vec())];
        assert!(matches!(
            stage(&dir.0, "1.0.0", &mismatch),
            Err(DeltaError::Mismatch(_))
        ));
        assert!(!staging.exists());

        // Staging again replaces stale content cleanly.
        fs::create_dir_all(&staging).unwrap();
        fs::write(staging.join("stale.txt"), b"stale").unwrap();
        let valid = vec![(entry("a.dll", b"ok"), b"ok".to_vec())];
        stage(&dir.0, "2.0.0", &valid).unwrap();
        assert!(!staging.join("stale.txt").exists());
        assert_eq!(pending(&dir.0).unwrap().version, "2.0.0");
    }

    #[test]
    fn pending_rejects_invalid_version_and_traversal_entries() {
        let dir = TempDir::new("pending-invalid");
        let staging = dir.0.join(STAGING_DIR);
        fs::create_dir_all(&staging).unwrap();
        let bad_version = Pending {
            version: "1.0\r\n".into(),
            files: vec![entry("a.dll", b"x")],
        };
        fs::write(
            staging.join(PENDING_FILE),
            serde_json::to_vec(&bad_version).unwrap(),
        )
        .unwrap();
        assert!(pending(&dir.0).is_none());

        let bad_path = Pending {
            version: "1.0.0".into(),
            files: vec![entry("../outside.dll", b"x")],
        };
        fs::write(
            staging.join(PENDING_FILE),
            serde_json::to_vec(&bad_path).unwrap(),
        )
        .unwrap();
        assert!(pending(&dir.0).is_none());
        assert_eq!(apply_pending(&dir.0).unwrap(), None);
        assert!(!staging.exists());
    }

    #[test]
    fn recover_interrupted_ignores_traversal_paths_in_tampered_journal() {
        let outer = TempDir::new("journal-outer");
        let dir = outer.0.join("app");
        fs::create_dir_all(&dir).unwrap();
        let victim = outer.0.join("keep.txt");
        fs::write(&victim, b"precious").unwrap();

        let journal = ApplyJournal {
            steps: vec![
                JournalStep::Placed {
                    path: "../keep.txt".into(),
                },
                JournalStep::MovedAside {
                    from: "../keep.txt".into(),
                    to: "../moved.txt".into(),
                },
            ],
        };
        let journal_path = dir.join(JOURNAL_FILE);
        write_synced_atomic(&journal_path, &serde_json::to_vec(&journal).unwrap()).unwrap();

        assert!(recover_interrupted(&dir));
        assert_eq!(fs::read(&victim).unwrap(), b"precious");
        assert!(!journal_path.exists());
    }

    #[cfg(unix)]
    #[test]
    fn nested_destination_link_never_redirects_a_delta() {
        let app = TempDir::new("nested-link");
        let other = TempDir::new("nested-outside");
        let victim = other.0.join("keep.dll");
        fs::write(&victim, b"old").unwrap();
        std::os::unix::fs::symlink(&other.0, app.0.join("sub")).unwrap();
        let files = [(entry("sub/keep.dll", b"new"), b"new".to_vec())];
        stage(&app.0, "2", &files).unwrap();
        assert!(apply_pending(&app.0).is_err());
        assert_eq!(fs::read(victim).unwrap(), b"old");
    }

    #[test]
    fn check_parents_allows_real_subdirs_and_rejects_file_parent() {
        let app = TempDir::new("check-parents");
        let sub = app.0.join("locales");
        fs::create_dir_all(&sub).unwrap();
        assert!(check_parents(&app.0, "locales/ru.pak").is_ok());
        assert!(check_parents(&app.0, "missing/deep/file.dll").is_ok());

        fs::write(app.0.join("blocked"), b"file").unwrap();
        assert!(check_parents(&app.0, "blocked/file.dll").is_err());
    }

    #[test]
    fn cleanup_respects_depth_limit_and_skips_hidden_dirs() {
        let dir = TempDir::new("cleanup-bounds");
        // Depth 4 (> 3) old backup should be left alone.
        let too_deep = dir.0.join("d1/d2/d3/d4");
        fs::create_dir_all(&too_deep).unwrap();
        let deep_old = too_deep.join(format!("deep.dll{OLD_SUFFIX}"));
        fs::write(&deep_old, b"old").unwrap();

        // Dot-directory old backup should be left alone.
        let hidden = dir.0.join(".hidden");
        fs::create_dir_all(&hidden).unwrap();
        let hidden_old = hidden.join(format!("h.dll{OLD_SUFFIX}"));
        fs::write(&hidden_old, b"old").unwrap();

        // Depth 3 old backup should be removed.
        let at_limit = dir.0.join("d1/d2/d3");
        let limit_old = at_limit.join(format!("ok.dll{OLD_SUFFIX}"));
        fs::write(&limit_old, b"old").unwrap();

        cleanup(&dir.0);
        assert!(deep_old.exists());
        assert!(hidden_old.exists());
        assert!(!limit_old.exists());
    }

    #[test]
    fn mark_failed_overwrites_previous_version_and_discard_ignores_missing() {
        let dir = TempDir::new("failed-overwrite");
        discard_staging(&dir.0);
        mark_failed(&dir.0, "1.0.0");
        assert!(failed_before(&dir.0, "1.0.0"));
        mark_failed(&dir.0, "1.1.0");
        assert!(!failed_before(&dir.0, "1.0.0"));
        assert!(failed_before(&dir.0, "1.1.0"));
        assert!(!failed_before(&dir.0, "1.1.0 "));
    }

    #[cfg(unix)]
    #[test]
    fn staging_symlinks_are_refused_without_deleting_targets() {
        let outer = TempDir::new("staging-symlink-outer");
        let target_dir = outer.0.join("target");
        fs::create_dir_all(&target_dir).unwrap();
        let keep = target_dir.join("keep.txt");
        fs::write(&keep, b"stay").unwrap();

        let app = outer.0.join("app");
        fs::create_dir_all(&app).unwrap();
        std::os::unix::fs::symlink(&target_dir, app.join(STAGING_DIR)).unwrap();

        assert!(pending(&app).is_none());
        discard_staging(&app);
        assert_eq!(fs::read(&keep).unwrap(), b"stay");
        assert!(matches!(stage(&app, "1.0.0", &[]), Err(DeltaError::Io(_))));
        assert_eq!(apply_pending(&app).unwrap(), None);
        cleanup(&app);
        assert_eq!(fs::read(&keep).unwrap(), b"stay");

        // A symlink inside a real staging folder is rejected by apply_files.
        let app2 = outer.0.join("app2");
        fs::create_dir_all(&app2).unwrap();
        let real = outer.0.join("real.dll");
        fs::write(&real, b"hello").unwrap();
        let files = vec![(entry("a.dll", b"hello"), b"hello".to_vec())];
        let staging = stage(&app2, "2.0.0", &files).unwrap();
        let staged = staging.join("files/a.dll");
        fs::remove_file(&staged).unwrap();
        std::os::unix::fs::symlink(&real, &staged).unwrap();
        assert!(matches!(apply_pending(&app2), Err(DeltaError::Mismatch(_))));
        assert_eq!(fs::read(&real).unwrap(), b"hello");

        // A symlink at the destination target is refused without overwriting it.
        let app3 = outer.0.join("app3");
        fs::create_dir_all(&app3).unwrap();
        let outside_file = outer.0.join("outside.dll");
        fs::write(&outside_file, b"keep-me").unwrap();
        std::os::unix::fs::symlink(&outside_file, app3.join("a.dll")).unwrap();
        stage(
            &app3,
            "3.0.0",
            &[(entry("a.dll", b"replace"), b"replace".to_vec())],
        )
        .unwrap();
        assert!(apply_pending(&app3).is_err());
        assert_eq!(fs::read(&outside_file).unwrap(), b"keep-me");
    }

    #[test]
    fn read_pending_rejects_case_duplicates_and_preserves_oversized_staging() {
        let dir = TempDir::new("pending-extra");
        let staging = dir.0.join(STAGING_DIR);
        fs::create_dir_all(&staging).unwrap();

        let dup = Pending {
            version: "1.0.0".into(),
            files: vec![entry("Foo.dll", b"a"), entry("foo.dll", b"b")],
        };
        fs::write(
            staging.join(PENDING_FILE),
            serde_json::to_vec(&dup).unwrap(),
        )
        .unwrap();
        assert!(pending(&dir.0).is_none());

        let bad_hash = Pending {
            version: "1.0.0".into(),
            files: vec![FileEntry {
                path: "a.dll".into(),
                size: 1,
                sha256: "not-hex".into(),
            }],
        };
        fs::write(
            staging.join(PENDING_FILE),
            serde_json::to_vec(&bad_hash).unwrap(),
        )
        .unwrap();
        assert!(pending(&dir.0).is_none());

        // Oversized pending.json is reported as an I/O error and staging is kept intact.
        fs::write(staging.join(PENDING_FILE), vec![b' '; 1024 * 1024 + 16]).unwrap();
        assert!(read_pending(&dir.0).is_err());
        cleanup(&dir.0);
        assert!(staging.exists());
    }

    #[test]
    fn recover_interrupted_keeps_oversized_journal_and_blocks_stage() {
        let dir = TempDir::new("oversized-journal");
        let steps: Vec<JournalStep> = (0..=MAX_FILES * 2)
            .map(|i| JournalStep::Placed {
                path: format!("f{i}.dll"),
            })
            .collect();
        let journal = ApplyJournal { steps };
        let journal_path = dir.0.join(JOURNAL_FILE);
        write_synced_atomic(&journal_path, &serde_json::to_vec(&journal).unwrap()).unwrap();

        assert!(!recover_interrupted(&dir.0));
        assert!(journal_path.exists());
        assert!(matches!(
            stage(&dir.0, "1.0.0", &[]),
            Err(DeltaError::Io(_))
        ));
    }

    #[test]
    fn write_synced_atomic_leaves_no_scratch_files() {
        let dir = TempDir::new("atomic-scratch");
        let target = dir.0.join("meta.json");
        write_synced_atomic(&target, br#"{"ok":true}"#).unwrap();
        write_synced_atomic(&target, br#"{"ok":false}"#).unwrap();
        assert_eq!(fs::read(&target).unwrap(), br#"{"ok":false}"#);
        let leftovers: Vec<_> = fs::read_dir(&dir.0)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty());
    }
}
