//! Download manager model: persistence, file-name hygiene and the safety
//! policy for opening downloaded files.
//!
//! On Windows, Chromium handles transfers through CEF. This module tracks
//! their state and decides when a file may be handed to the Windows shell.
//! A completed transfer alone says nothing about a file's reputation.

use std::path::{Path, PathBuf};

use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;

use crate::storage::{now_ms, Result};

#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum DownloadState {
    InProgress,
    Paused,
    Completed,
    Interrupted,
    Cancelled,
}

impl DownloadState {
    pub const fn as_str(self) -> &'static str {
        match self {
            DownloadState::InProgress => "in_progress",
            DownloadState::Paused => "paused",
            DownloadState::Completed => "completed",
            DownloadState::Interrupted => "interrupted",
            DownloadState::Cancelled => "cancelled",
        }
    }

    pub fn parse(value: &str) -> DownloadState {
        match value {
            "in_progress" => DownloadState::InProgress,
            "paused" => DownloadState::Paused,
            "completed" => DownloadState::Completed,
            "cancelled" => DownloadState::Cancelled,
            _ => DownloadState::Interrupted,
        }
    }

    pub const fn is_active(self) -> bool {
        matches!(self, DownloadState::InProgress | DownloadState::Paused)
    }
}

/// How risky it is to open a file of this type.
#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum Danger {
    /// A type that is only ever displayed or played when opened.
    Safe,
    /// Anything else: a type that can run code or reconfigure the system
    /// when opened (programs, scripts, installers, shortcuts, documents with
    /// macros or scripts...), or a type the browser does not know. Opening
    /// one from the download list takes an explicit confirmation.
    Executable,
}

impl Danger {
    pub const fn as_str(self) -> &'static str {
        match self {
            Danger::Safe => "safe",
            Danger::Executable => "executable",
        }
    }
}

#[derive(Serialize, Clone, Debug, PartialEq, Hash)]
pub struct Download {
    pub id: i64,
    pub url: String,
    pub path: String,
    pub mime: String,
    /// -1 when the size is unknown.
    pub total_bytes: i64,
    pub received_bytes: i64,
    pub state: DownloadState,
    pub danger: Danger,
    pub error: Option<String>,
    pub started_at: i64,
    pub ended_at: Option<i64>,
    /// Started in a private window: listed only to private windows.
    #[serde(skip)]
    pub private: bool,
    /// The network context of the tab it was made in (`default`, or
    /// `proxy:<id>` for a tab bound to a proxy): it is started again there.
    #[serde(skip)]
    pub context: String,
}

pub mod view;

/// A process-local display cache hint. Never use this for file operations:
/// those re-read the database and check the caller's privacy mode. Running
/// rows are mutable in JS (byte events), so always send their current state.
pub fn page_delta(items: &[Download], known: &[(i64, String)]) -> Vec<serde_json::Value> {
    use std::{
        collections::HashMap,
        hash::{BuildHasher, RandomState},
        sync::OnceLock,
    };
    static HASH: OnceLock<RandomState> = OnceLock::new();
    let hash = HASH.get_or_init(RandomState::new);
    let hints: HashMap<_, _> = known
        .iter()
        .take(512)
        .map(|(id, token)| (*id, token.as_str()))
        .collect();
    items
        .iter()
        .map(|item| {
            if item.state.is_active() {
                // Only clients which understand progress patches echo this
                // distinct key. A change to anything but counters forces a row.
                let fingerprint = hash.hash_one((
                    item.id, &item.url, &item.path, &item.mime, item.state,
                    item.danger, &item.error, item.started_at, item.ended_at, item.private, &item.context,
                ));
                let token = format!("p{fingerprint:016x}");
                if hints.get(&item.id).copied() == Some(token.as_str()) {
                    return serde_json::json!({"progress":[item.id, item.received_bytes, item.total_bytes]});
                }
                let mut row = view::row(item);
                row["progress_key"] = token.into();
                return row;
            }
            let token = format!("{:016x}", hash.hash_one(item));
            if hints.get(&item.id).copied() == Some(token.as_str()) {
                return item.id.into();
            }
            let mut row = view::row(item);
            row["cache_key"] = token.into();
            row
        })
        .collect()
}

/// File types that are inert when opened: they are shown or played, and
/// nothing in them runs or configures anything.
///
/// The question is asked this way round on purpose. Windows knows hundreds
/// of file types that execute, script or reconfigure something when opened,
/// and new ones keep being found; a list of the dangerous ones is never
/// complete. A list of the harmless ones only has to be right about what is
/// on it - everything else, known or unknown, with or without an extension,
/// is opened from the download list only after an explicit confirmation.
const INERT_EXTENSIONS: &[&str] = &[
    // Text and data.
    "txt", "log", "md", "csv", "tsv", "json", "yaml", "yml", "toml",
    // Documents without macros or scripts.
    "pdf", "epub", "docx", "xlsx", "pptx", "odt", "ods", "odp",
    // Images (not SVG: it is a document that can carry script).
    "jpg", "jpeg", "png", "gif", "webp", "bmp", "tif", "tiff", "ico", "avif", "heic",
    // Audio and video.
    "mp3", "wav", "flac", "ogg", "oga", "opus", "m4a", "aac", "mp4", "m4v", "mkv", "webm", "mov",
    "avi", "mpg", "mpeg", "3gp", // Archives (opening one shows what is inside).
    "zip", "7z", "rar", "tar", "gz", "tgz", "bz2", "xz", "zst",
];

/// Classifies a file by its (final) extension.
pub fn classify_danger(path: &str) -> Danger {
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    // Windows ignores trailing dots and spaces: "evil.exe." runs as evil.exe.
    let name = name.trim_end_matches(['.', ' ']);
    let extension = match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => ext.to_ascii_lowercase(),
        // No extension: nothing says what opening it does.
        _ => return Danger::Executable,
    };
    if INERT_EXTENSIONS.contains(&extension.as_str()) {
        Danger::Safe
    } else {
        Danger::Executable
    }
}

const RESERVED_NAMES: &[&str] = &[
    "con",
    "prn",
    "aux",
    "nul",
    "conin$",
    "conout$",
    "com1",
    "com2",
    "com3",
    "com4",
    "com5",
    "com6",
    "com7",
    "com8",
    "com9",
    "lpt1",
    "lpt2",
    "lpt3",
    "lpt4",
    "lpt5",
    "lpt6",
    "lpt7",
    "lpt8",
    "lpt9",
    // Windows reads the superscript digits as COM1-3 and LPT1-3 too.
    "com\u{b9}",
    "com\u{b2}",
    "com\u{b3}",
    "lpt\u{b9}",
    "lpt\u{b2}",
    "lpt\u{b3}",
];

/// Is `name` (a whole file name) one Windows takes for a device rather than
/// a file? It looks only at what comes before the first dot, and ignores
/// spaces and dots at its end: "nul.txt", "CON .log" and "aux..pdf" are all
/// devices.
fn is_device_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or("");
    let stem = stem.trim_end_matches([' ', '.']).to_lowercase();
    RESERVED_NAMES.contains(&stem.as_str())
}

/// Turns an untrusted suggested file name into a safe single path component.
pub fn sanitize_filename(name: &str) -> String {
    // Keep only the last component of anything path-like.
    let name = name.rsplit(['/', '\\']).next().unwrap_or(name);
    let mut clean: String = name
        .chars()
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '|' | '?' | '*' => '_',
            c if c.is_control() => '_',
            // Bidirectional overrides can make "exe.txt" read as "txt.exe".
            '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{200E}' | '\u{200F}' => '_',
            c => c,
        })
        .collect();
    clean = clean.trim().trim_matches(['.', ' ']).to_string();
    if clean.is_empty() {
        return "download".to_string();
    }
    if is_device_name(&clean) {
        clean.insert(0, '_');
    }
    // Windows counts UTF-16 units. Leave the existing headroom for the
    // directory, collision suffix and Chromium's temporary extension.
    const MAX_UNITS: usize = 150;
    if clean.encode_utf16().count() > MAX_UNITS {
        let ext = clean
            .rfind('.')
            .map(|dot| &clean[dot..])
            .filter(|ext| ext.chars().count() <= 17)
            .unwrap_or("");
        let mut units = ext.encode_utf16().count();
        let end = clean
            .char_indices()
            .find_map(|(index, ch)| {
                units += ch.len_utf16();
                (units > MAX_UNITS).then_some(index)
            })
            .unwrap_or(clean.len());
        return format!("{}{ext}", clean[..end].trim_end_matches(['.', ' ']));
    }
    clean
}

/// Picks a path in `dir` that does not exist yet: `name.ext`, `name (1).ext`...
pub fn unique_path(dir: &Path, filename: &str, exists: impl Fn(&Path) -> bool) -> PathBuf {
    let filename = sanitize_filename(filename);
    let candidate = dir.join(&filename);
    if !exists(&candidate) {
        return candidate;
    }
    let (stem, ext) = match filename.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => (stem.to_string(), format!(".{ext}")),
        _ => (filename.clone(), String::new()),
    };
    for n in 1..10_000 {
        let candidate = dir.join(format!("{stem} ({n}){ext}"));
        if !exists(&candidate) {
            return candidate;
        }
    }
    dir.join(format!("{stem} ({}){ext}", now_ms()))
}

/// Names given to downloads still running, kept in memory: a name is free
/// when there is no such file and no running download has it. Nothing is
/// written to claim a name - an empty file left in its place was taken by
/// the engine for a file that exists, and it then saved under another name
/// ("file (1).exe"), leaving the empty one behind.
static RESERVED: std::sync::Mutex<Vec<PathBuf>> = std::sync::Mutex::new(Vec::new());

fn reserved() -> std::sync::MutexGuard<'static, Vec<PathBuf>> {
    RESERVED
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

// Before either file exists the filesystem cannot detect case collisions.
// Compare UTF-16 directly so non-ASCII names follow Windows ordinal casing.
#[cfg(windows)]
fn same_destination(a: &Path, b: &Path) -> bool {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Globalization::{CompareStringOrdinal, CSTR_EQUAL};

    if a == b {
        return true;
    }
    let left: Vec<_> = a.as_os_str().encode_wide().collect();
    let right: Vec<_> = b.as_os_str().encode_wide().collect();
    // SAFETY: both slices remain valid for the duration of this call.
    unsafe { CompareStringOrdinal(&left, &right, true) == CSTR_EQUAL }
}

#[cfg(not(windows))]
fn same_destination(a: &Path, b: &Path) -> bool {
    a == b
}

/// [`unique_path`] for a download that starts now: a name no file and no
/// other running download has, kept for this one until [`release_path`].
/// Two downloads of the same name that start before either file lands on
/// disk get different names.
pub fn reserve_unique_path(dir: &Path, filename: &str) -> PathBuf {
    let mut reserved = reserved();
    let path = unique_path(dir, filename, |candidate| {
        std::fs::symlink_metadata(candidate).is_ok()
            || reserved
                .iter()
                .any(|taken| same_destination(taken, candidate))
    });
    reserved.push(path.clone());
    path
}

/// The download that had `path` reserved has ended (or saves elsewhere).
pub fn release_path(path: &Path) {
    reserved().retain(|taken| !same_destination(taken, path));
}

/// Owns the final name even when the engine reports a temporary path.
/// Explicit dialog selections do not own another transfer's reservation.
#[derive(Debug, PartialEq)]
pub struct DownloadTarget {
    path: PathBuf,
    reserved: bool,
}

impl DownloadTarget {
    pub fn reserve(dir: &Path, name: &str) -> Self {
        Self {
            path: reserve_unique_path(dir, name),
            reserved: true,
        }
    }

    pub fn selected(path: PathBuf) -> Self {
        Self {
            path,
            reserved: false,
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for DownloadTarget {
    fn drop(&mut self) {
        if self.reserved {
            release_path(&self.path);
        }
    }
}

/// What the browser does when asked to open a downloaded file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpenDecision {
    /// Hand the file to the shell.
    Open,
    /// Ask the user first: the file type can run code.
    Confirm,
    /// Refuse: not a finished download we know about.
    Refuse,
}

/// Opening policy. Only finished downloads recorded by this browser may be
/// opened; executable types always need an explicit confirmation.
pub fn open_decision(download: &Download) -> OpenDecision {
    if download.state != DownloadState::Completed {
        return OpenDecision::Refuse;
    }
    // Re-classify from the path: never trust the stored column alone.
    match classify_danger(&download.path) {
        Danger::Executable => OpenDecision::Confirm,
        Danger::Safe => OpenDecision::Open,
    }
}

fn row_to_download(row: &rusqlite::Row<'_>) -> rusqlite::Result<Download> {
    let path: String = row.get(2)?;
    let state = row.get_ref(6)?;
    let state = state.as_str().map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(6, state.data_type(), Box::new(error))
    })?;
    Ok(Download {
        id: row.get(0)?,
        url: row.get(1)?,
        mime: row.get(3)?,
        total_bytes: row.get(4)?,
        received_bytes: row.get(5)?,
        state: DownloadState::parse(state),
        danger: classify_danger(&path),
        error: row.get(7)?,
        started_at: row.get(8)?,
        ended_at: row.get(9)?,
        private: row.get(10)?,
        context: row.get(11)?,
        path,
    })
}

const COLUMNS: &str = "id, url, path, mime, total_bytes, received_bytes, state, error, \
     started_at, ended_at, private, context";

const QUALIFIED_COLUMNS: &str = "downloads.id, downloads.url, downloads.path, downloads.mime, \
     downloads.total_bytes, downloads.received_bytes, downloads.state, downloads.error, \
     downloads.started_at, downloads.ended_at, downloads.private, downloads.context";

/// Case-insensitive substring check matching `history::fold(haystack).contains(folded_needle)`
/// without allocating when both inputs are ASCII.
fn contains_folded(haystack: &str, folded_needle: &str) -> bool {
    if haystack.is_ascii() && folded_needle.is_ascii() {
        let h = haystack.as_bytes();
        let n = folded_needle.as_bytes();
        if n.is_empty() {
            return true;
        }
        return n.len() <= h.len() && h.windows(n.len()).any(|w| w.eq_ignore_ascii_case(n));
    }
    crate::history::fold(haystack).contains(folded_needle)
}

/// The largest number a download was ever recorded under (0: none), including
/// rows that have since been cleared.
pub fn max_id(conn: &Connection) -> Result<i64> {
    Ok(conn
        .prepare_cached(
            "SELECT MAX(
                COALESCE((SELECT MAX(id) FROM downloads), 0),
                COALESCE((SELECT highest FROM download_id_seq WHERE singleton = 1), 0)
             )",
        )?
        .query_row([], |row| row.get(0))?)
}

/// Where a download was made: in a private window or not, and in which
/// network context (see [`Download::context`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Origin {
    pub private: bool,
    pub context: String,
}

impl Origin {
    /// An ordinary window's tab of the default context.
    pub fn default_context() -> Origin {
        Origin {
            private: false,
            context: crate::tabs::DEFAULT_CONTEXT.to_string(),
        }
    }
}

/// Records a download under a number the caller chose (the browser numbers
/// downloads as they start, without waiting for the database).
pub fn insert_with_id(
    conn: &Connection,
    id: i64,
    url: &str,
    path: &str,
    mime: &str,
    total_bytes: i64,
    origin: &Origin,
) -> Result<()> {
    conn.prepare_cached(
        "INSERT INTO downloads (id, url, path, mime, total_bytes, received_bytes, state, danger, started_at, private, context)
         VALUES (?1, ?2, ?3, ?4, ?5, 0, 'in_progress', ?6, ?7, ?8, ?9)",
    )?
    .execute(params![
        id,
        url,
        path,
        mime,
        total_bytes,
        classify_danger(path).as_str(),
        now_ms(),
        origin.private,
        origin.context
    ])?;
    Ok(())
}

/// Records a new download with an explicit [`Origin`] (privacy mode and
/// network context), allocating above the high-water mark so cleared IDs are
/// never reused.
pub fn insert_with_origin(
    conn: &Connection,
    url: &str,
    path: &str,
    mime: &str,
    total_bytes: i64,
    origin: &Origin,
) -> Result<i64> {
    conn.execute_batch("SAVEPOINT download_insert")?;
    let outcome = (|| -> Result<i64> {
        let id = max_id(conn)?
            .checked_add(1)
            .ok_or_else(|| crate::storage::Error::Invalid("download id overflow".into()))?;
        insert_with_id(conn, id, url, path, mime, total_bytes, origin)?;
        Ok(id)
    })();
    if outcome.is_ok() {
        if let Err(err) = conn.execute_batch("RELEASE download_insert") {
            let _ = conn.execute_batch("ROLLBACK TO download_insert; RELEASE download_insert");
            return Err(err.into());
        }
    } else {
        let _ = conn.execute_batch("ROLLBACK TO download_insert; RELEASE download_insert");
    }
    outcome
}

/// Records a new download and returns its id. `private`: it was started in
/// a private window, and the record goes when those windows do
/// ([`forget_private`]).
pub fn insert(
    conn: &Connection,
    url: &str,
    path: &str,
    mime: &str,
    total_bytes: i64,
    private: bool,
) -> Result<i64> {
    let origin = Origin {
        private,
        context: crate::tabs::DEFAULT_CONTEXT.to_string(),
    };
    insert_with_origin(conn, url, path, mime, total_bytes, &origin)
}

/// Removes the records of downloads started in private windows. With
/// `also_running` false, transfers still under way keep their record until
/// they end (the list has to show them); at start-up nothing is running and
/// everything goes.
pub fn forget_private(conn: &Connection, also_running: bool) -> Result<usize> {
    Ok(conn.execute(
        if also_running {
            "DELETE FROM downloads WHERE private = 1"
        } else {
            "DELETE FROM downloads WHERE private = 1 AND state NOT IN ('in_progress', 'paused')"
        },
        [],
    )?)
}

/// Was this download started in a private window?
pub fn is_private(conn: &Connection, id: i64) -> Result<bool> {
    Ok(conn
        .prepare_cached("SELECT private FROM downloads WHERE id = ?1")?
        .query_row([id], |row| row.get::<_, bool>(0))
        .optional()?
        .unwrap_or(false))
}

/// Records the progress of a running download. `interrupted`: the engine
/// stopped it (why, as `interrupt_reason_<n>`) and it waits to be resumed -
/// kept in `error` while it does, so that the list says it failed rather
/// than that the user paused it; `None` (running again, or paused by the
/// user) clears it.
pub fn update_progress(
    conn: &Connection,
    id: i64,
    received_bytes: i64,
    total_bytes: i64,
    state: DownloadState,
    interrupted: Option<&str>,
) -> Result<()> {
    conn.prepare_cached(
        "UPDATE downloads SET received_bytes = MAX(0, ?2),
             total_bytes = CASE WHEN ?3 > 0 THEN ?3 ELSE total_bytes END,
             state = ?4, error = ?5
         WHERE id = ?1 AND state IN ('in_progress', 'paused')
           AND (received_bytes IS NOT MAX(0, ?2) OR (?3 > 0 AND total_bytes IS NOT ?3)
                OR state IS NOT ?4 OR error IS NOT ?5)",
    )?
    .execute(params![
        id,
        received_bytes,
        total_bytes,
        state.as_str(),
        interrupted
    ])?;
    Ok(())
}

/// Marks a download as finished (completed, interrupted or cancelled).
pub fn finish(
    conn: &Connection,
    id: i64,
    state: DownloadState,
    path: Option<&str>,
    error: Option<&str>,
) -> Result<()> {
    finish_with_bytes(conn, id, state, path, error, 0, 0)
}

/// Marks a download as finished. On success, the final received byte count
/// describes the saved file more accurately than an earlier expected size.
/// Keep the existing fallback when the engine reports no final byte counts.
pub fn finish_with_bytes(
    conn: &Connection,
    id: i64,
    state: DownloadState,
    path: Option<&str>,
    error: Option<&str>,
    received_bytes: i64,
    total_bytes: i64,
) -> Result<()> {
    conn.prepare_cached(
        "UPDATE downloads SET state = ?2, error = ?3, ended_at = ?4,
             path = COALESCE(?5, path),
             danger = CASE WHEN ?5 IS NULL THEN danger ELSE ?6 END,
             total_bytes = CASE WHEN ?2 = 'completed' AND ?8 > 0 THEN ?8
                                WHEN ?7 > 0 THEN ?7
                                ELSE total_bytes END,
             received_bytes = CASE WHEN ?2 = 'completed' AND ?8 > 0 THEN ?8
                                   WHEN ?2 = 'completed' AND ?7 > 0 THEN ?7
                                   WHEN ?2 = 'completed' THEN MAX(received_bytes, total_bytes)
                                   ELSE MAX(received_bytes, ?8) END
         WHERE id = ?1",
    )?
    .execute(params![
        id,
        state.as_str(),
        error,
        now_ms(),
        path,
        path.map(|p| classify_danger(p).as_str()).unwrap_or("safe"),
        total_bytes.max(0),
        received_bytes.max(0),
    ])?;
    Ok(())
}

/// A slow drive can answer after the user cleared the list. Only enrich the
/// same completed row. Never insert or change the lifecycle of a transfer.
pub fn record_file_size(conn: &Connection, id: i64, path: &str, size: i64) -> Result<bool> {
    if size <= 0 {
        return Ok(false);
    }
    Ok(conn
        .prepare_cached(
            "UPDATE downloads SET total_bytes=?3, received_bytes=?3
              WHERE id=?1 AND path=?2 AND state='completed'
              AND (total_bytes<>?3 OR received_bytes<>?3)",
        )?
        .execute(params![id, path, size])?
        != 0)
}

pub fn get(conn: &Connection, id: i64) -> Result<Option<Download>> {
    conn.prepare_cached(
        "SELECT id, url, path, mime, total_bytes, received_bytes, state, error,
                started_at, ended_at, private, context
         FROM downloads WHERE id = ?1",
    )?
    .query_row([id], row_to_download)
    .optional()
    .map_err(Into::into)
}

/// Downloads, newest first, optionally filtered by URL/path substring.
/// `private`: those of private windows, for a private window; the others,
/// for an ordinary one - what was downloaded in a private window is not
/// shown in an ordinary one, as in other browsers.
///
/// The text is compared without regard to case in every alphabet, not only
/// in ASCII as SQLite's `lower()` and `LIKE` do: a file saved as
/// "Отчёт.pdf" is found by "отчёт". The list of downloads is short enough
/// to be compared here rather than kept folded in a column of its own.
pub fn list(
    conn: &Connection,
    text: &str,
    limit: u32,
    offset: u32,
    private: bool,
) -> Result<Vec<Download>> {
    list_before(conn, text, limit, offset, private, None)
}

/// Continue from the last displayed item even if newer rows were added or
/// removed. The original offset API remains available for existing callers.
pub fn list_before(
    conn: &Connection,
    text: &str,
    limit: u32,
    offset: u32,
    private: bool,
    before: Option<(i64, i64)>,
) -> Result<Vec<Download>> {
    list_filtered(
        conn,
        text,
        limit,
        offset,
        private,
        before,
        &ListFilter::default(),
    )
}

#[derive(Default, serde::Deserialize)]
#[serde(default)]
pub struct ListFilter {
    pub state: String,
    pub extension: String,
    pub oldest: bool,
}

pub fn list_filtered(
    conn: &Connection,
    text: &str,
    limit: u32,
    offset: u32,
    private: bool,
    before: Option<(i64, i64)>,
    filter: &ListFilter,
) -> Result<Vec<Download>> {
    let (op, order, edge) = if filter.oldest {
        (">", "ASC", i64::MIN)
    } else {
        ("<", "DESC", i64::MAX)
    };
    let (time, id) = before.unwrap_or((edge, edge));
    let limit = limit.min(1000);
    let needle = crate::history::fold(text.trim());
    let extension = filter.extension.trim().trim_start_matches('.');
    let state = match filter.state.as_str() {
        "active" => " AND state IN ('in_progress','paused')",
        "completed" => " AND state='completed'",
        "cancelled" => " AND state='cancelled'",
        "interrupted" => " AND state='interrupted'",
        "paused" => " AND state='paused'",
        "in_progress" => " AND state='in_progress'",
        _ => "",
    };
    // Only fixed SQL fragments above. Apply both cursor components in
    // the same direction even when hundreds of transfers share a timestamp.
    let filter_clause =
        format!("FROM downloads WHERE private=?1 AND (started_at,id) {op} (?2,?3){state} ORDER BY started_at {order},id {order}");
    if needle.is_empty() && extension.is_empty() {
        let mut stmt = conn.prepare_cached(&format!(
            "SELECT {COLUMNS} {filter_clause} LIMIT ?4 OFFSET ?5"
        ))?;
        let rows = stmt.query_map(params![private, time, id, limit, offset], row_to_download)?;
        return rows
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into);
    }
    let limit = limit as usize;
    let mut stmt = conn.prepare_cached(&format!("SELECT id, url, path {filter_clause}"))?;
    let mut rows = stmt.query(params![private, time, id])?;
    let mut matched_ids: Vec<i64> = Vec::with_capacity(limit.min(64));
    let mut skipped = 0;
    while matched_ids.len() < limit {
        let Some(row) = rows.next()? else {
            break;
        };
        // Most entries in a filtered search will not be shown. Read only
        // their searchable text, and fetch full rows only after paging.
        let matches = |column| -> rusqlite::Result<bool> {
            let value = row.get_ref(column)?;
            let text = value.as_str().map_err(|error| {
                rusqlite::Error::FromSqlConversionFailure(
                    column,
                    value.data_type(),
                    Box::new(error),
                )
            })?;
            Ok(contains_folded(text, &needle))
        };
        if !extension.is_empty() {
            let value = row.get_ref(2)?;
            let path = value.as_str().map_err(|e| {
                rusqlite::Error::FromSqlConversionFailure(2, value.data_type(), Box::new(e))
            })?;
            let name = path
                .rsplit(['/', '\\'])
                .next()
                .unwrap_or_default()
                .trim_end_matches(['.', ' ']);
            let ext_matches = name.len() > extension.len() + 1
                && name[name.len() - extension.len()..].eq_ignore_ascii_case(extension)
                && name.as_bytes()[name.len() - extension.len() - 1] == b'.';
            if !ext_matches {
                continue;
            }
        }
        if !needle.is_empty() && !matches(1)? && !matches(2)? {
            continue;
        }
        if skipped < offset {
            skipped += 1;
            continue;
        }
        matched_ids.push(row.get(0)?);
    }
    if matched_ids.is_empty() {
        return Ok(Vec::new());
    }
    let json_ids = serde_json::to_string(&matched_ids).unwrap_or_else(|_| "[]".to_string());
    let mut by_id = std::collections::HashMap::with_capacity(matched_ids.len());
    let mut full = conn.prepare_cached(&format!(
        "SELECT {COLUMNS} FROM downloads WHERE id IN (SELECT value FROM json_each(?1))"
    ))?;
    let loaded = full.query_map([json_ids], row_to_download)?;
    for row in loaded {
        let item = row?;
        by_id.insert(item.id, item);
    }
    Ok(matched_ids
        .into_iter()
        .filter_map(|row_id| by_id.remove(&row_id))
        .collect())
}

/// Keep long transfers within reach in the small toolbar menu. Fetch any
/// missing live IDs in a single `json_each` query instead of per-ID lookups.
pub fn recent(conn: &Connection, private: bool, live: &[i64]) -> Result<Vec<Download>> {
    const N: usize = 8;
    let mut rows = list(conn, "", N as u32, 0, private)?;
    if live.is_empty() {
        return Ok(rows);
    }
    let mut missing = Vec::with_capacity(live.len());
    let mut seen = std::collections::HashSet::with_capacity(live.len() + rows.len());
    seen.extend(rows.iter().map(|row| row.id));
    for &id in live {
        if seen.insert(id) {
            missing.push(id);
        }
    }
    if !missing.is_empty() {
        let missing_json = serde_json::to_string(&missing)
            .map_err(|err| crate::storage::Error::Invalid(err.to_string()))?;
        let mut stmt = conn.prepare_cached(&format!(
            "SELECT {QUALIFIED_COLUMNS} FROM json_each(?1) j
             CROSS JOIN downloads ON downloads.id = j.value
             WHERE downloads.private = ?2
               AND downloads.state IN ('in_progress', 'paused')"
        ))?;
        let extra = stmt
            .query_map(params![missing_json, private], row_to_download)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows.extend(extra);
    }
    rows.sort_unstable_by_key(|row| {
        std::cmp::Reverse((row.state.is_active(), row.started_at, row.id))
    });
    rows.truncate(N);
    Ok(rows)
}

/// Can a download that stopped be started again from its address? Only one
/// that failed or was cancelled, and only from the web: a `data:` or `blob:`
/// address belonged to the page that made it and is gone with it.
pub fn retryable(download: &Download) -> bool {
    matches!(
        download.state,
        DownloadState::Interrupted | DownloadState::Cancelled
    ) && url::Url::parse(&download.url)
        .map(|url| matches!(url.scheme(), "http" | "https"))
        .unwrap_or(false)
}

/// Removes an entry from the list (the file on disk is left alone).
pub fn remove(conn: &Connection, id: i64) -> Result<()> {
    conn.prepare_cached("DELETE FROM downloads WHERE id = ?1")?
        .execute([id])?;
    Ok(())
}

/// Clears finished downloads from the list.
pub fn clear_finished(conn: &Connection) -> Result<usize> {
    Ok(conn
        .prepare_cached("DELETE FROM downloads WHERE state NOT IN ('in_progress', 'paused')")?
        .execute([])?)
}

/// Clears finished downloads strictly for the caller's window mode (`private`).
pub fn clear_finished_for_mode(
    conn: &rusqlite::Connection,
    private: bool,
) -> crate::storage::Result<usize> {
    Ok(conn
        .prepare_cached(
            "DELETE FROM downloads WHERE private = ?1 AND state NOT IN ('in_progress', 'paused')",
        )?
        .execute([private])?)
}

/// Whether at least one finished (completed, interrupted, or cancelled) download
/// exists in the caller's window mode.
pub fn has_finished_for_mode(conn: &Connection, private: bool) -> Result<bool> {
    Ok(conn
        .prepare_cached(
            "SELECT EXISTS(SELECT 1 FROM downloads WHERE private = ?1 AND state NOT IN ('in_progress', 'paused'))",
        )?
        .query_row([private], |r| r.get::<_, i64>(0))?
        != 0)
}

/// Clears finished downloads strictly for the caller's window mode (`private`)
/// within `[from_ms, to_ms)`.
pub fn clear_range_for_mode(
    conn: &Connection,
    private: bool,
    from_ms: i64,
    to_ms: i64,
) -> Result<usize> {
    Ok(conn
        .prepare_cached(
            "DELETE FROM downloads WHERE private = ?1 AND started_at >= ?2 AND started_at < ?3 AND state NOT IN ('in_progress', 'paused')",
        )?
        .execute(rusqlite::params![private, from_ms, to_ms])?)
}

/// Clears finished downloads matching `state` for `private`.
/// Accepted values: `"all"` (default), `"completed"`, `"interrupted"`,
/// `"cancelled"`, `"failed_and_cancelled"`.
pub fn clear_by_state_for_mode(
    conn: &Connection,
    private: bool,
    state: Option<&str>,
) -> std::result::Result<usize, &'static str> {
    let sql = match state.unwrap_or("all") {
        "" | "all" => {
            "DELETE FROM downloads WHERE private = ?1 AND state NOT IN ('in_progress', 'paused')"
        }
        "completed" => "DELETE FROM downloads WHERE private = ?1 AND state = 'completed'",
        "interrupted" => "DELETE FROM downloads WHERE private = ?1 AND state = 'interrupted'",
        "cancelled" => "DELETE FROM downloads WHERE private = ?1 AND state = 'cancelled'",
        "failed_and_cancelled" => {
            "DELETE FROM downloads WHERE private = ?1 AND state IN ('interrupted', 'cancelled')"
        }
        _ => return Err("unknown download state filter"),
    };
    let mut stmt = conn.prepare_cached(sql).map_err(|_| "storage error")?;
    stmt.execute([private]).map_err(|_| "storage error")
}

/// Returns up to `limit` retryable (interrupted/cancelled, http/https) downloads
/// for the caller's window mode.
pub fn retryable_failed_targets(
    conn: &Connection,
    private: bool,
    limit: usize,
) -> Result<Vec<(String, String)>> {
    let mut stmt = conn.prepare_cached(
        "SELECT url, context FROM downloads
         WHERE private = ?1 AND state IN ('interrupted', 'cancelled')
         ORDER BY started_at DESC, id DESC
         LIMIT ?2",
    )?;
    let rows = stmt
        .query_map(params![private, limit.clamp(1, 50) as i64], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows
        .into_iter()
        .filter(|(url, _)| {
            let trimmed = url.trim_start();
            trimmed.len() >= 7
                && (trimmed[..7].eq_ignore_ascii_case("http://")
                    || (trimmed.len() >= 8 && trimmed[..8].eq_ignore_ascii_case("https://")))
        })
        .collect())
}

/// Clears entries started in `from_ms..to_ms`, except running ones.
pub fn clear_range(conn: &Connection, from_ms: i64, to_ms: i64) -> Result<usize> {
    Ok(conn
        .prepare_cached(
            "DELETE FROM downloads WHERE started_at >= ?1 AND started_at < ?2
                 AND state NOT IN ('in_progress', 'paused')",
        )?
        .execute(params![from_ms, to_ms])?)
}

/// Transfers from a previous run cannot be resumed and are marked interrupted.
/// Leave files alone: their names do not prove that they still belong to the
/// old transfer, and another application or the user may have replaced them.
pub fn mark_stale_interrupted(conn: &Connection) -> Result<usize> {
    Ok(conn
        .prepare_cached(
            "UPDATE downloads SET state = 'interrupted', error = 'browser_closed', ended_at = ?1
             WHERE state IN ('in_progress', 'paused')",
        )?
        .execute([now_ms()])?)
}

/// Number of running downloads.
pub fn active_count(conn: &Connection) -> Result<i64> {
    Ok(conn
        .prepare_cached("SELECT COUNT(*) FROM downloads WHERE state IN ('in_progress', 'paused')")?
        .query_row([], |r| r.get(0))?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::{open_memory_connection, PROFILE_SCHEMA};

    fn conn() -> Connection {
        open_memory_connection(&PROFILE_SCHEMA).unwrap()
    }

    #[test]
    fn downloads_are_recorded_under_the_number_the_browser_gave_them() {
        let conn = conn();
        assert_eq!(max_id(&conn).unwrap(), 0);
        let first = insert(&conn, "https://e.test/a.zip", "/d/a.zip", "", 10, false).unwrap();
        assert_eq!(max_id(&conn).unwrap(), first);
        // The browser numbers the next one itself, from the largest.
        insert_with_id(
            &conn,
            first + 1,
            "https://e.test/b.zip",
            "/d/b.zip",
            "",
            20,
            &Origin::default_context(),
        )
        .unwrap();
        assert_eq!(max_id(&conn).unwrap(), first + 1);
        let second = get(&conn, first + 1).unwrap().unwrap();
        assert_eq!(second.path, "/d/b.zip");
        assert_eq!(second.total_bytes, 20);
        // A number taken is refused, not overwritten.
        assert!(insert_with_id(
            &conn,
            first,
            "https://e.test/c.zip",
            "/d/c.zip",
            "",
            0,
            &Origin::default_context()
        )
        .is_err());
    }

    #[test]
    fn danger_classification() {
        for path in [
            "C:\\Users\\me\\Downloads\\setup.exe",
            "setup.EXE",
            "invoice.pdf.exe",
            "evil.exe.",
            "evil.exe  ",
            "evil.exe . .",
            "script.ps1",
            "macro.docm",
            "shortcut.lnk",
            "/home/me/run.sh",
            "installer.msi",
            "page.hta",
            "disk.iso",
            // Types a list of "dangerous extensions" keeps missing.
            "desktop.rdp",
            "app.appref-ms",
            "component.sct",
            "sandbox.wsb",
            "look.theme",
            "query.iqy",
            "sheet.slk",
            "old.doc",
            "old.xls",
            "old.ppt",
            "text.rtf",
            "page.html",
            "page.htm",
            "page.xhtml",
            "picture.svg",
            "data.xml",
            "movie.wmv",
            "playlist.asx",
            "font.ttf",
            "letter.eml",
            "notes.one",
            // Unknown types, and no type at all.
            "data.qqq",
            "file.",
            "exe",
            "no_extension",
            ".bashrc",
            "",
        ] {
            assert_eq!(classify_danger(path), Danger::Executable, "{path}");
        }
        for path in [
            "photo.jpg",
            "PHOTO.JPG",
            "report.pdf",
            "archive.zip",
            "notes.txt",
            "song.mp3",
            "clip.mkv",
            "table.xlsx",
            "my.exe.txt",
            "C:\\dir.exe\\file.txt",
            "trailing.txt. ",
        ] {
            assert_eq!(classify_danger(path), Danger::Safe, "{path}");
        }
    }

    #[test]
    fn nothing_known_to_run_code_is_on_the_inert_list() {
        // The other way round: types known to execute, script or configure.
        for dangerous in [
            "exe",
            "msi",
            "msp",
            "mst",
            "msix",
            "msixbundle",
            "appx",
            "appxbundle",
            "appinstaller",
            "com",
            "scr",
            "pif",
            "cpl",
            "bat",
            "cmd",
            "ps1",
            "psm1",
            "psd1",
            "ps1xml",
            "vbs",
            "vbe",
            "vb",
            "js",
            "jse",
            "ws",
            "wsf",
            "wsc",
            "wsh",
            "hta",
            "jar",
            "jnlp",
            "lnk",
            "url",
            "scf",
            "inf",
            "ins",
            "isp",
            "reg",
            "msc",
            "msh",
            "msh1",
            "msh2",
            "mshxml",
            "application",
            "gadget",
            "dll",
            "ocx",
            "sys",
            "drv",
            "chm",
            "hlp",
            "iso",
            "img",
            "vhd",
            "vhdx",
            "settingcontent-ms",
            "website",
            "docm",
            "dotm",
            "xlsm",
            "xltm",
            "xlam",
            "pptm",
            "potm",
            "ppam",
            "ppsm",
            "sldm",
            "py",
            "pyw",
            "rb",
            "pl",
            "sh",
            "apk",
            "deb",
            "rpm",
            "action",
            "workflow",
            "library-ms",
            "search-ms",
            "diagcab",
            "diagcfg",
            "diagpkg",
            "cab",
            "xll",
            "wll",
            "xbap",
            "ade",
            "adp",
            "mde",
            "accde",
            "rdp",
            "appref-ms",
            "sct",
            "wsb",
            "theme",
            "themepack",
            "iqy",
            "slk",
            "doc",
            "dot",
            "xls",
            "xlt",
            "ppt",
            "pot",
            "pps",
            "rtf",
            "html",
            "htm",
            "xhtml",
            "mht",
            "mhtml",
            "svg",
            "xml",
            "xsl",
            "wmv",
            "wma",
            "asx",
            "asf",
            "ttf",
            "otf",
            "eml",
            "msg",
            "one",
            "pub",
            "vsd",
            "torrent",
            "php",
            "lua",
            "ahk",
            "command",
            "dmg",
            "pkg",
            "app",
            "desktop",
            "scpt",
            "terminal",
        ] {
            assert!(
                !INERT_EXTENSIONS.contains(&dangerous),
                "{dangerous} must not open without a confirmation"
            );
        }
        // Lower case, no dots, no duplicates.
        let mut seen = std::collections::HashSet::new();
        for inert in INERT_EXTENSIONS {
            assert_eq!(*inert, inert.to_ascii_lowercase());
            assert!(!inert.contains('.') && !inert.is_empty());
            assert!(seen.insert(*inert), "{inert} is listed twice");
        }
    }

    #[test]
    fn filename_sanitizing() {
        assert_eq!(sanitize_filename("report.pdf"), "report.pdf");
        assert_eq!(sanitize_filename("../../etc/passwd"), "passwd");
        assert_eq!(
            sanitize_filename("..\\..\\Windows\\system32\\evil.dll"),
            "evil.dll"
        );
        assert_eq!(sanitize_filename("C:\\autoexec.bat"), "autoexec.bat");
        assert_eq!(
            sanitize_filename("a<b>c:d\"e|f?g*h.txt"),
            "a_b_c_d_e_f_g_h.txt"
        );
        assert_eq!(sanitize_filename("name.txt. . ."), "name.txt");
        assert_eq!(sanitize_filename("   "), "download");
        assert_eq!(sanitize_filename(""), "download");
        assert_eq!(sanitize_filename("..."), "download");
        assert_eq!(sanitize_filename(".htaccess"), "htaccess");
        assert_eq!(sanitize_filename("CON"), "_CON");
        assert_eq!(sanitize_filename("nul.txt"), "_nul.txt");
        assert_eq!(sanitize_filename("COM1.log"), "_COM1.log");
        // What Windows also takes for a device: spaces before the dot, the
        // console's own names, superscript port numbers.
        assert_eq!(sanitize_filename("con .txt"), "_con .txt");
        assert_eq!(sanitize_filename("AUX  .tar.gz"), "_AUX  .tar.gz");
        assert_eq!(sanitize_filename("CONIN$"), "_CONIN$");
        assert_eq!(sanitize_filename("conout$.log"), "_conout$.log");
        assert_eq!(sanitize_filename("COM\u{b9}.txt"), "_COM\u{b9}.txt");
        assert_eq!(sanitize_filename("lpt\u{b3}"), "_lpt\u{b3}");
        // Names that only begin like a device are files.
        assert_eq!(sanitize_filename("console.log"), "console.log");
        assert_eq!(sanitize_filename("com10.txt"), "com10.txt");
        assert_eq!(sanitize_filename("nullable.json"), "nullable.json");
        assert_eq!(sanitize_filename("tab\tnew\nline.txt"), "tab_new_line.txt");
        // Right-to-left override spoofing ("...gpj.exe" shown as "...exe.jpg").
        assert_eq!(sanitize_filename("photo\u{202E}gpj.exe"), "photo_gpj.exe");
        assert_eq!(sanitize_filename("отчёт 2026.pdf"), "отчёт 2026.pdf");
    }

    #[test]
    fn long_names_keep_extension() {
        let long = format!("{}.tar.gz", "x".repeat(400));
        let clean = sanitize_filename(&long);
        assert_eq!(clean.chars().count(), 150);
        assert!(clean.ends_with(".gz"));
        let long_unicode = format!("{}.pdf", "я".repeat(400));
        let clean = sanitize_filename(&long_unicode);
        assert_eq!(clean.chars().count(), 150);
        assert!(clean.ends_with(".pdf"));
    }

    #[test]
    fn long_download_names_fit_windows_even_with_surrogate_pairs() {
        let name = format!("{}.exe", "🎬".repeat(145));
        let clean = sanitize_filename(&name);
        assert_eq!(clean, format!("{}.exe", "🎬".repeat(73)));
        assert_eq!(clean.encode_utf16().count(), 150);
        assert_eq!(sanitize_filename(". . CON.txt"), "_CON.txt");
        let stem = "x".repeat(144);
        let trailing = format!("{stem} more text.more");
        assert_eq!(sanitize_filename(&trailing), format!("{stem}.more"));
    }

    #[test]
    fn unique_paths() {
        let dir = Path::new("/downloads");
        let taken = [
            "/downloads/a.txt",
            "/downloads/a (1).txt",
            "/downloads/noext",
        ];
        let exists = |p: &Path| taken.contains(&p.to_string_lossy().replace('\\', "/").as_str());
        assert_eq!(unique_path(dir, "b.txt", exists), dir.join("b.txt"));
        assert_eq!(unique_path(dir, "a.txt", exists), dir.join("a (2).txt"));
        assert_eq!(unique_path(dir, "noext", exists), dir.join("noext (1)"));
        assert_eq!(
            unique_path(dir, "../../a.txt", exists),
            dir.join("a (2).txt")
        );
    }

    #[test]
    fn running_programs_still_require_confirmation() {
        for path in [
            "C:\\d\\velocity.exe",
            "setup.MSI",
            "run.ps1",
            "evil.exe.",
            "a.lnk",
            "x.jar",
            "page.html",
            "image.svg",
            "disk.iso",
            "data.bin",
            "noext",
            ".exe",
        ] {
            assert_eq!(classify_danger(path), Danger::Executable, "{path}");
        }
        for path in ["a.zip", "b.pdf"] {
            assert_eq!(classify_danger(path), Danger::Safe, "{path}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn simultaneous_downloads_respect_windows_case_folding() {
        let dir = tempfile::tempdir().unwrap();
        let first = reserve_unique_path(dir.path(), "Отчёт.PDF");
        let second = reserve_unique_path(dir.path(), "отчёт.pdf");
        assert_eq!(second, dir.path().join("отчёт (1).pdf"));
        release_path(&first);
        release_path(&second);
    }

    #[cfg(unix)]
    #[test]
    fn a_dangling_symlink_still_occupies_a_download_name() {
        let dir = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink("missing", dir.path().join("report.txt")).unwrap();
        let path = reserve_unique_path(dir.path(), "report.txt");
        assert_eq!(path, dir.path().join("report (1).txt"));
        release_path(&path);
    }

    #[test]
    fn only_the_owner_releases_the_final_download_name() {
        let dir = tempfile::tempdir().unwrap();
        let first = DownloadTarget::reserve(dir.path(), "movie.mp4");
        let path = first.path().to_owned();
        drop(DownloadTarget::selected(path.clone()));
        let concurrent = DownloadTarget::reserve(dir.path(), "movie.mp4");
        assert_ne!(concurrent.path(), path);
        drop(first);
        let retry = DownloadTarget::reserve(dir.path(), "movie.mp4");
        assert_eq!(retry.path(), path);
    }

    #[test]
    fn a_reserved_name_is_not_given_twice_and_nothing_is_written() {
        let dir = tempfile::tempdir().unwrap();
        // Two downloads suggested as "a.txt" before either has landed on
        // disk do not get the same file, and no file is made for either.
        let first = reserve_unique_path(dir.path(), "a.txt");
        assert_eq!(first, dir.path().join("a.txt"));
        assert!(!first.exists());
        let second = reserve_unique_path(dir.path(), "a.txt");
        assert_eq!(second, dir.path().join("a (1).txt"));
        // A file there takes the name as well.
        std::fs::write(dir.path().join("b.exe"), b"x").unwrap();
        assert_eq!(
            reserve_unique_path(dir.path(), "b.exe"),
            dir.path().join("b (1).exe")
        );
        // Once the first download ended, its name is free again.
        release_path(&first);
        assert_eq!(reserve_unique_path(dir.path(), "a.txt"), first);
        for path in [first, second, dir.path().join("b (1).exe")] {
            release_path(&path);
        }
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn lifecycle_in_database() {
        let conn = conn();
        let id = insert(
            &conn,
            "https://example.com/file.zip",
            "/d/file.zip",
            "application/zip",
            1000,
            false,
        )
        .unwrap();
        assert_eq!(active_count(&conn).unwrap(), 1);
        update_progress(&conn, id, 400, 1000, DownloadState::InProgress, None).unwrap();
        let d = get(&conn, id).unwrap().unwrap();
        assert_eq!(
            (d.received_bytes, d.state),
            (400, DownloadState::InProgress)
        );
        assert_eq!(open_decision(&d), OpenDecision::Refuse);

        finish(
            &conn,
            id,
            DownloadState::Completed,
            Some("/d/file (1).zip"),
            None,
        )
        .unwrap();
        let d = get(&conn, id).unwrap().unwrap();
        assert_eq!(d.state, DownloadState::Completed);
        assert_eq!(d.received_bytes, 1000);
        assert_eq!(d.path, "/d/file (1).zip");
        assert!(d.ended_at.is_some());
        assert_eq!(open_decision(&d), OpenDecision::Open);
        assert_eq!(active_count(&conn).unwrap(), 0);

        // A delayed progress event cannot revert a finished download back to in_progress.
        update_progress(&conn, id, 600, 1000, DownloadState::InProgress, None).unwrap();
        let after = get(&conn, id).unwrap().unwrap();
        assert_eq!(after.state, DownloadState::Completed);
        assert_eq!(after.received_bytes, 1000);

        // Instant download with unknown total (-1) still ends at 100% with final bytes.
        let fast = insert(
            &conn,
            "https://example.com/fast.txt",
            "/d/fast.txt",
            "",
            -1,
            false,
        )
        .unwrap();
        finish_with_bytes(&conn, fast, DownloadState::Completed, None, None, 512, 512).unwrap();
        let fast_row = get(&conn, fast).unwrap().unwrap();
        assert_eq!(fast_row.state, DownloadState::Completed);
        assert_eq!((fast_row.received_bytes, fast_row.total_bytes), (512, 512));
    }

    #[test]
    fn completed_download_replaces_a_stale_size_estimate_with_final_bytes() {
        let conn = conn();
        for (final_received, final_total) in [(512, -1), (512, 1024), (-1, 512)] {
            let id = insert(&conn, "https://example.com/a", "/d/a", "", 1024, false).unwrap();
            update_progress(&conn, id, 800, 1024, DownloadState::InProgress, None).unwrap();
            finish_with_bytes(
                &conn,
                id,
                DownloadState::Completed,
                None,
                None,
                final_received,
                final_total,
            )
            .unwrap();
            let row = get(&conn, id).unwrap().unwrap();
            assert_eq!((row.received_bytes, row.total_bytes), (512, 512));
        }
    }

    #[test]
    fn stopped_downloads_keep_final_counts_without_claiming_the_whole_file() {
        let conn = conn();
        for state in [DownloadState::Cancelled, DownloadState::Interrupted] {
            let id = insert(&conn, "https://example.com/a", "/d/a", "", -1, false).unwrap();
            finish_with_bytes(&conn, id, state, None, None, 128, 512).unwrap();
            let row = get(&conn, id).unwrap().unwrap();
            assert_eq!((row.received_bytes, row.total_bytes), (128, 512));
            assert_eq!(open_decision(&row), OpenDecision::Refuse);

            let id = insert(&conn, "https://example.com/b", "/d/b", "", 512, false).unwrap();
            update_progress(&conn, id, 256, 512, DownloadState::InProgress, None).unwrap();
            finish_with_bytes(&conn, id, state, None, None, -1, -1).unwrap();
            let row = get(&conn, id).unwrap().unwrap();
            assert_eq!((row.received_bytes, row.total_bytes), (256, 512));
        }
    }

    #[test]
    fn a_download_the_engine_stopped_says_why_until_it_runs_again() {
        let conn = conn();
        let id = insert(
            &conn,
            "https://example.com/big.iso",
            "/d/big.iso",
            "",
            1000,
            false,
        )
        .unwrap();
        update_progress(&conn, id, 300, 1000, DownloadState::InProgress, None).unwrap();
        // The network failed; the engine can resume it: still active,
        // waiting to be resumed, with the reason.
        update_progress(
            &conn,
            id,
            300,
            1000,
            DownloadState::Paused,
            Some("interrupt_reason_12"),
        )
        .unwrap();
        let stopped = get(&conn, id).unwrap().unwrap();
        assert_eq!(stopped.state, DownloadState::Paused);
        assert!(stopped.state.is_active());
        assert_eq!(stopped.error.as_deref(), Some("interrupt_reason_12"));
        assert_eq!(active_count(&conn).unwrap(), 1);
        // Resumed: running, and the reason is gone.
        update_progress(&conn, id, 400, 1000, DownloadState::InProgress, None).unwrap();
        let running = get(&conn, id).unwrap().unwrap();
        assert_eq!(running.state, DownloadState::InProgress);
        assert_eq!(running.error, None);
        // Paused by the user: no reason.
        update_progress(&conn, id, 450, 1000, DownloadState::Paused, None).unwrap();
        assert_eq!(get(&conn, id).unwrap().unwrap().error, None);
        // A late report cannot touch a download that has ended.
        finish(&conn, id, DownloadState::Cancelled, None, None).unwrap();
        update_progress(
            &conn,
            id,
            500,
            1000,
            DownloadState::Paused,
            Some("interrupt_reason_14"),
        )
        .unwrap();
        let ended = get(&conn, id).unwrap().unwrap();
        assert_eq!(ended.state, DownloadState::Cancelled);
        assert_eq!(ended.error, None);
    }

    #[test]
    fn executables_need_confirmation() {
        let conn = conn();
        let id = insert(
            &conn,
            "https://example.com/setup.exe",
            "/d/setup.exe",
            "",
            -1,
            false,
        )
        .unwrap();
        finish(&conn, id, DownloadState::Completed, None, None).unwrap();
        let d = get(&conn, id).unwrap().unwrap();
        assert_eq!(d.danger, Danger::Executable);
        assert_eq!(open_decision(&d), OpenDecision::Confirm);
        // Even if the stored danger column were tampered with, the path decides.
        conn.execute("UPDATE downloads SET danger = 'safe'", [])
            .unwrap();
        assert_eq!(
            open_decision(&get(&conn, id).unwrap().unwrap()),
            OpenDecision::Confirm
        );
    }

    #[test]
    fn records_of_private_downloads_go_with_the_private_windows() {
        let conn = conn();
        let normal = insert(
            &conn,
            "https://example.com/a.zip",
            "/d/a.zip",
            "",
            -1,
            false,
        )
        .unwrap();
        let done = insert(&conn, "https://example.com/p.zip", "/d/p.zip", "", -1, true).unwrap();
        let running = insert(&conn, "https://example.com/q.zip", "/d/q.zip", "", -1, true).unwrap();
        finish(&conn, done, DownloadState::Completed, None, None).unwrap();
        assert!(is_private(&conn, done).unwrap());
        assert!(!is_private(&conn, normal).unwrap());
        assert!(!is_private(&conn, 9999).unwrap());

        // The last private window closes: finished private downloads are
        // forgotten, a transfer still under way keeps its entry for now.
        assert_eq!(forget_private(&conn, false).unwrap(), 1);
        assert!(get(&conn, done).unwrap().is_none());
        assert!(get(&conn, running).unwrap().is_some());
        assert!(get(&conn, normal).unwrap().is_some());

        // The next start: nothing of a private window is left.
        assert_eq!(forget_private(&conn, true).unwrap(), 1);
        assert!(get(&conn, running).unwrap().is_none());
        assert!(get(&conn, normal).unwrap().is_some());
        assert_eq!(forget_private(&conn, true).unwrap(), 0);
    }

    #[test]
    fn a_window_lists_the_downloads_of_its_own_kind() {
        let conn = conn();
        let normal = insert(
            &conn,
            "https://example.com/report.pdf",
            "/d/report.pdf",
            "",
            -1,
            false,
        )
        .unwrap();
        let private = insert(
            &conn,
            "https://example.com/secret.pdf",
            "/d/secret.pdf",
            "",
            -1,
            true,
        )
        .unwrap();
        let ids = |private: bool, text: &str| -> Vec<i64> {
            list(&conn, text, 10, 0, private)
                .unwrap()
                .into_iter()
                .map(|d| d.id)
                .collect()
        };
        // What was downloaded in a private window is not shown in an
        // ordinary one, searched for or not - and the other way round.
        assert_eq!(ids(false, ""), [normal]);
        assert_eq!(ids(false, "secret"), Vec::<i64>::new());
        assert_eq!(ids(false, "pdf"), [normal]);
        assert_eq!(ids(true, ""), [private]);
        assert_eq!(ids(true, "pdf"), [private]);
        assert!(get(&conn, private).unwrap().unwrap().private);
        assert!(!get(&conn, normal).unwrap().unwrap().private);
    }

    #[test]
    fn the_context_a_download_was_made_in_is_kept() {
        let conn = conn();
        let origin = Origin {
            private: false,
            context: "proxy:5".into(),
        };
        insert_with_id(
            &conn,
            7,
            "https://example.com/a.zip",
            "/d/a.zip",
            "",
            -1,
            &origin,
        )
        .unwrap();
        let made = get(&conn, 7).unwrap().unwrap();
        assert_eq!(made.context, "proxy:5");
        assert!(!made.private);
        // Recorded without one (before contexts were kept): the default.
        let older = insert(
            &conn,
            "https://example.com/b.zip",
            "/d/b.zip",
            "",
            -1,
            false,
        )
        .unwrap();
        assert_eq!(
            get(&conn, older).unwrap().unwrap().context,
            crate::tabs::DEFAULT_CONTEXT
        );
        // Neither is told to the page that lists them.
        let listed = serde_json::to_value(get(&conn, 7).unwrap().unwrap()).unwrap();
        assert!(listed.get("context").is_none() && listed.get("private").is_none());
    }

    #[test]
    fn interrupted_and_cancelled_cannot_be_opened() {
        let conn = conn();
        let a = insert(
            &conn,
            "https://example.com/a.txt",
            "/d/a.txt",
            "",
            -1,
            false,
        )
        .unwrap();
        finish(&conn, a, DownloadState::Interrupted, None, Some("network")).unwrap();
        let b = insert(
            &conn,
            "https://example.com/b.txt",
            "/d/b.txt",
            "",
            -1,
            false,
        )
        .unwrap();
        finish(&conn, b, DownloadState::Cancelled, None, None).unwrap();
        for id in [a, b] {
            assert_eq!(
                open_decision(&get(&conn, id).unwrap().unwrap()),
                OpenDecision::Refuse
            );
        }
        assert_eq!(
            get(&conn, a).unwrap().unwrap().error.as_deref(),
            Some("network")
        );
    }

    #[test]
    fn only_a_stopped_web_download_can_be_retried() {
        let conn = conn();
        let mut ids = Vec::new();
        for (url, state) in [
            (
                "https://example.com/a.zip",
                Some(DownloadState::Interrupted),
            ),
            ("http://example.com/b.zip", Some(DownloadState::Cancelled)),
            ("https://example.com/c.zip", Some(DownloadState::Completed)),
            ("https://example.com/d.zip", None),
            (
                "blob:https://example.com/1",
                Some(DownloadState::Interrupted),
            ),
            ("data:text/plain,hi", Some(DownloadState::Interrupted)),
        ] {
            let id = insert(&conn, url, "/d/x", "", -1, false).unwrap();
            if let Some(state) = state {
                finish(&conn, id, state, None, None).unwrap();
            }
            ids.push(id);
        }
        let retryable: Vec<bool> = ids
            .iter()
            .map(|id| retryable(&get(&conn, *id).unwrap().unwrap()))
            .collect();
        assert_eq!(retryable, [true, true, false, false, false, false]);
        for (id, allowed) in ids.iter().zip(retryable) {
            let item = get(&conn, *id).unwrap().unwrap();
            assert_eq!(view::row(&item)["retryable"], allowed);
        }
        let mut item = get(&conn, ids[0]).unwrap().unwrap();
        for scheme in ["DATA", "blob"] {
            item.url = format!("{scheme}:{}", "x".repeat(65536));
            let row = view::row(&item);
            assert_eq!(row["url"], format!("{}:", scheme.to_lowercase()));
            assert_eq!(row["retryable"], false);
            assert!(row.to_string().len() < 512);
            assert!(row.get("context").is_none());
        }
    }

    #[test]
    fn stale_downloads_are_interrupted_at_startup() {
        let conn = conn();
        insert(
            &conn,
            "https://example.com/a.bin",
            "/d/a.bin",
            "",
            -1,
            false,
        )
        .unwrap();
        let done = insert(
            &conn,
            "https://example.com/b.bin",
            "/d/b.bin",
            "",
            -1,
            false,
        )
        .unwrap();
        finish(&conn, done, DownloadState::Completed, None, None).unwrap();
        assert_eq!(mark_stale_interrupted(&conn).unwrap(), 1);
        let all = list(&conn, "", 10, 0, false).unwrap();
        assert_eq!(
            all.iter()
                .filter(|d| d.state == DownloadState::Interrupted)
                .count(),
            1
        );
        assert_eq!(
            all.iter()
                .filter(|d| d.state == DownloadState::Completed)
                .count(),
            1
        );
    }

    #[test]
    fn interrupted_download_repair_preserves_files_at_recorded_names() {
        let dir = tempfile::tempdir().unwrap();
        let claimed = dir.path().join("big.iso");
        std::fs::write(&claimed, b"").unwrap();
        let partial = dir.path().join("big.iso.crdownload");
        std::fs::write(&partial, b"another application's data").unwrap();
        let conn = conn();
        let id = insert(
            &conn,
            "https://example.com/big.iso",
            &claimed.to_string_lossy(),
            "",
            -1,
            false,
        )
        .unwrap();
        assert_eq!(mark_stale_interrupted(&conn).unwrap(), 1);
        assert_eq!(
            get(&conn, id).unwrap().unwrap().state,
            DownloadState::Interrupted
        );
        assert_eq!(std::fs::read(&claimed).unwrap(), b"");
        assert_eq!(
            std::fs::read(&partial).unwrap(),
            b"another application's data"
        );
    }

    #[test]
    fn download_pages_keep_ties_and_private_boundaries_after_edits() {
        let conn = conn();
        for n in 1..=310 {
            insert(
                &conn,
                "https://example.org",
                &format!("/Отчёт{n}.pdf"),
                "",
                10,
                n % 10 == 0,
            )
            .unwrap();
        }
        conn.execute("UPDATE downloads SET started_at = 42", [])
            .unwrap();
        let top = list(&conn, "", 3, 0, false).unwrap();
        assert_eq!(top[2].id, 307);
        remove(&conn, 308).unwrap();
        for filter in ["", "отчет"] {
            let next = list_before(
                &conn,
                filter,
                3,
                0,
                false,
                Some((top[2].started_at, top[2].id)),
            )
            .unwrap();
            assert_eq!(
                next.iter().map(|d| d.id).collect::<Vec<_>>(),
                [306, 305, 304]
            );
        }
    }

    #[test]
    fn recent_downloads_keep_long_transfers_visible_in_their_mode() {
        let conn = conn();
        for n in 1..=11 {
            let id = insert(&conn, "https://example.org", "foo", "", 20, n == 2).unwrap();
            if n > 3 {
                finish(&conn, id, DownloadState::Completed, None, None).unwrap();
            }
        }
        update_progress(&conn, 3, 1, 20, DownloadState::Paused, None).unwrap();
        let rows = recent(&conn, false, &[1, 2, 3, 11, 101]).unwrap();
        assert_eq!(
            rows.iter().map(|d| d.id).collect::<Vec<_>>(),
            [3, 1, 11, 10, 9, 8, 7, 6]
        );
    }

    #[test]
    fn late_size_checks_cannot_recreate_or_retarget_a_download() {
        let db = conn();
        let id = insert(&db, "https://a.example", "a.pdf", "", -1, false).unwrap();
        assert!(!record_file_size(&db, id, "a.pdf", 900).unwrap());
        finish(&db, id, DownloadState::Completed, Some("a (1).pdf"), None).unwrap();
        assert!(!record_file_size(&db, id, "a.pdf", 900).unwrap());
        assert!(record_file_size(&db, id, "a (1).pdf", 300).unwrap());
        assert!(!record_file_size(&db, id, "a (1).pdf", 300).unwrap());
        let item = get(&db, id).unwrap().unwrap();
        assert_eq!((item.received_bytes, item.total_bytes), (300, 300));
        clear_finished(&db).unwrap();
        assert!(!record_file_size(&db, id, "a (1).pdf", 400).unwrap());
        assert!(get(&db, id).unwrap().is_none());
    }

    #[test]
    fn list_filter_remove_clear() {
        let conn = conn();
        let a = insert(
            &conn,
            "https://example.com/Report.PDF",
            "/d/Report.PDF",
            "",
            -1,
            false,
        )
        .unwrap();
        let b = insert(
            &conn,
            "https://other.example/x.zip",
            "/d/x.zip",
            "",
            -1,
            false,
        )
        .unwrap();
        finish(&conn, a, DownloadState::Completed, None, None).unwrap();
        assert_eq!(list(&conn, "report", 10, 0, false).unwrap().len(), 1);
        assert_eq!(list(&conn, "", 10, 0, false).unwrap().len(), 2);
        assert_eq!(list(&conn, "", 1, 1, false).unwrap().len(), 1);
        assert_eq!(
            clear_finished(&conn).unwrap(),
            1,
            "running downloads stay listed"
        );
        assert_eq!(list(&conn, "", 10, 0, false).unwrap()[0].id, b);
        remove(&conn, b).unwrap();
        assert!(list(&conn, "", 10, 0, false).unwrap().is_empty());
    }

    #[test]
    fn the_list_is_searched_without_regard_to_case_in_any_alphabet() {
        let conn = open_memory_connection(&PROFILE_SCHEMA).unwrap();
        for (url, path) in [
            ("https://site.example/a", r"C:\Загрузки\Отчёт за 2026.pdf"),
            ("https://site.example/b", r"C:\Загрузки\ПЛАН.docx"),
            ("https://ПРИМЕР.рф/c", r"C:\Загрузки\100%_done.txt"),
            ("https://site.example/d", r"C:\Загрузки\notes.txt"),
        ] {
            insert(&conn, url, path, "", -1, false).unwrap();
        }
        let names = |text: &str| -> Vec<String> {
            list(&conn, text, 10, 0, false)
                .unwrap()
                .into_iter()
                .map(|d| file_name_of(&d.path))
                .collect()
        };
        assert_eq!(names("отчёт"), ["Отчёт за 2026.pdf"]);
        assert_eq!(names("ОТЧЁТ"), ["Отчёт за 2026.pdf"]);
        assert_eq!(names("план"), ["ПЛАН.docx"]);
        assert_eq!(names("пример.рф"), ["100%_done.txt"]);
        // Characters LIKE treats as patterns are only themselves.
        assert_eq!(names("%"), ["100%_done.txt"]);
        assert_eq!(names("_"), ["100%_done.txt"]);
        assert!(names("нет такого").is_empty());
        // Newest first, and paging counts only what matched.
        assert_eq!(names("загрузки").len(), 4);
        let page = list(&conn, "загрузки", 2, 1, false).unwrap();
        assert_eq!(
            page.iter()
                .map(|d| file_name_of(&d.path))
                .collect::<Vec<_>>(),
            ["100%_done.txt", "ПЛАН.docx"]
        );
    }

    #[test]
    fn search_pages_only_matching_rows_of_the_requested_privacy_mode() {
        let conn = conn();
        let add =
            |url: &str, path: &str, private| insert(&conn, url, path, "", -1, private).unwrap();
        let oldest = add("https://example.com/report", "/d/first.txt", false);
        add("https://example.com/other", "/d/no-match.txt", false);
        let middle = add("https://example.com/file", "/d/Report.exe", false);
        let hidden = add("https://example.com/report", "/d/private.txt", true);
        let newest = add("https://example.com/report", "/d/new.txt", false);
        conn.execute("UPDATE downloads SET started_at = 100", [])
            .unwrap();

        let all = list(&conn, " REPORT ", 10, 0, false).unwrap();
        assert_eq!(
            all.iter().map(|download| download.id).collect::<Vec<_>>(),
            [newest, middle, oldest],
        );
        let page = list(&conn, "report", 1, 1, false).unwrap();
        assert_eq!(page, [get(&conn, middle).unwrap().unwrap()]);
        assert_eq!(page[0].danger, Danger::Executable);
        assert!(list(&conn, "report", 0, 0, false).unwrap().is_empty());
        assert_eq!(list(&conn, "report", 10, 0, true).unwrap()[0].id, hidden);
    }

    fn file_name_of(path: &str) -> String {
        path.rsplit('\\').next().unwrap_or(path).to_string()
    }

    #[test]
    fn release_path_matches_case_insensitively_and_avoids_reservation_leak() {
        let dir = std::env::temp_dir().join(format!("velocity-dl-rel-{}", std::process::id()));
        let first = reserve_unique_path(&dir, "Отчёт.pdf");
        assert_eq!(first, dir.join("Отчёт.pdf"));
        // Release using different casing (as Windows/CEF can report).
        #[cfg(windows)]
        release_path(&dir.join("отчёт.pdf"));
        #[cfg(not(windows))]
        release_path(&first);
        let again = reserve_unique_path(&dir, "Отчёт.pdf");
        release_path(&again);
        assert_eq!(again, dir.join("Отчёт.pdf"));
    }

    #[test]
    fn update_progress_preserves_known_total_bytes_and_clamps_negative_received() {
        let conn = open_memory_connection(&PROFILE_SCHEMA).unwrap();
        let id = insert(
            &conn,
            "https://site.example/big.bin",
            "big.bin",
            "",
            1024,
            false,
        )
        .unwrap();
        update_progress(&conn, id, -50, -1, DownloadState::Paused, Some("net_reset")).unwrap();
        let dl = get(&conn, id).unwrap().unwrap();
        assert_eq!(dl.received_bytes, 0);
        assert_eq!(dl.total_bytes, 1024);
        assert_eq!(dl.state, DownloadState::Paused);
        assert_eq!(dl.error.as_deref(), Some("net_reset"));
    }

    #[test]
    fn cleared_downloads_never_reuse_ids_and_origin_context_is_persisted() {
        let conn = open_memory_connection(&PROFILE_SCHEMA).unwrap();
        let first = insert(&conn, "https://a.example/1", "1.bin", "", 10, false).unwrap();
        let origin = Origin {
            private: false,
            context: "proxy:9".into(),
        };
        let second =
            insert_with_origin(&conn, "https://a.example/2", "2.bin", "", 20, &origin).unwrap();
        assert_eq!(second, first + 1);
        assert_eq!(get(&conn, second).unwrap().unwrap().context, "proxy:9");

        finish(&conn, first, DownloadState::Completed, None, None).unwrap();
        finish(&conn, second, DownloadState::Completed, None, None).unwrap();
        assert_eq!(clear_finished(&conn).unwrap(), 2);
        assert_eq!(max_id(&conn).unwrap(), second);

        let third = insert(&conn, "https://a.example/3", "3.bin", "", 30, false).unwrap();
        assert_eq!(third, second + 1);
    }

    #[test]
    fn recent_batches_missing_live_downloads_without_duplicates_or_private_leaks() {
        let conn = open_memory_connection(&PROFILE_SCHEMA).unwrap();
        let old_pub = insert(
            &conn,
            "https://a.example/old.zip",
            "old.zip",
            "",
            100,
            false,
        )
        .unwrap();
        let old_priv = insert(
            &conn,
            "https://a.example/priv.zip",
            "priv.zip",
            "",
            100,
            true,
        )
        .unwrap();
        let old_done = insert(
            &conn,
            "https://a.example/done.zip",
            "done.zip",
            "",
            100,
            false,
        )
        .unwrap();
        finish(&conn, old_done, DownloadState::Completed, None, None).unwrap();
        conn.execute(
            "UPDATE downloads SET started_at = ?2 WHERE id = ?1",
            params![old_pub, 10i64],
        )
        .unwrap();
        conn.execute(
            "UPDATE downloads SET started_at = ?2 WHERE id = ?1",
            params![old_priv, 11i64],
        )
        .unwrap();
        conn.execute(
            "UPDATE downloads SET started_at = ?2 WHERE id = ?1",
            params![old_done, 12i64],
        )
        .unwrap();
        for i in 0..10 {
            let id = insert(
                &conn,
                &format!("https://a.example/new{i}.zip"),
                &format!("new{i}.zip"),
                "",
                10,
                false,
            )
            .unwrap();
            finish(&conn, id, DownloadState::Completed, None, None).unwrap();
            conn.execute(
                "UPDATE downloads SET started_at = ?2 WHERE id = ?1",
                params![id, 1000i64 + i],
            )
            .unwrap();
        }
        let items = recent(&conn, false, &[old_pub, old_pub, old_priv, old_done, 9999]).unwrap();
        assert_eq!(items.len(), 8);
        assert_eq!(items[0].id, old_pub);
        assert!(!items.iter().any(|item| item.id == old_priv));
        assert!(!items.iter().any(|item| item.id == old_done));
        assert_eq!(items.iter().filter(|item| item.id == old_pub).count(), 1);
    }

    #[test]
    fn list_before_cursor_paginates_same_millisecond_rows_without_gaps_or_duplicates() {
        let conn = open_memory_connection(&PROFILE_SCHEMA).unwrap();
        let mut inserted = Vec::new();
        for i in 0..5 {
            let id = insert(
                &conn,
                &format!("https://a.example/f{i}.bin"),
                &format!("f{i}.bin"),
                "",
                i,
                false,
            )
            .unwrap();
            conn.execute("UPDATE downloads SET started_at = 5000 WHERE id = ?1", [id])
                .unwrap();
            inserted.push(id);
        }
        inserted.reverse();
        let mut seen = Vec::new();
        let mut cursor = None;
        loop {
            let page = list_before(&conn, "", 2, 0, false, cursor).unwrap();
            if page.is_empty() {
                break;
            }
            let last = page.last().unwrap();
            cursor = Some((last.started_at, last.id));
            seen.extend(page.into_iter().map(|d| d.id));
        }
        assert_eq!(seen, inserted);
    }

    #[test]
    fn sanitize_filename_handles_bidi_device_names_and_utf16_truncation() {
        assert_eq!(sanitize_filename("report\u{202E}fdp.exe"), "report_fdp.exe");
        assert_eq!(sanitize_filename("CON .log"), "_CON .log");
        assert_eq!(sanitize_filename("   ...  "), "download");
        let long = format!("{}.tar.gz", "ж".repeat(200));
        let clean = sanitize_filename(&long);
        assert!(clean.ends_with(".gz"));
        assert!(clean.encode_utf16().count() <= 150);
    }

    #[test]
    fn insert_with_origin_overflow_and_trigger_failure_leave_state_clean() {
        let conn = conn();
        conn.execute(
            "UPDATE download_id_seq SET highest = ?1 WHERE singleton = 1",
            [i64::MAX],
        )
        .unwrap();
        assert!(insert(&conn, "https://a.example/x", "x.bin", "", 1, false).is_err());

        conn.execute(
            "UPDATE download_id_seq SET highest = 5 WHERE singleton = 1",
            [],
        )
        .unwrap();
        conn.execute_batch(
            "CREATE TEMP TRIGGER fail_dl_insert BEFORE INSERT ON downloads
             BEGIN SELECT RAISE(ABORT, 'simulated insert failure'); END;",
        )
        .unwrap();
        assert!(insert(&conn, "https://a.example/y", "y.bin", "", 1, false).is_err());
        assert_eq!(max_id(&conn).unwrap(), 5);
        assert_eq!(active_count(&conn).unwrap(), 0);
    }

    #[test]
    fn range_private_stale_and_file_size_guards_behave_accurately() {
        let conn = conn();
        let active_pub = insert(&conn, "https://a.example/act", "act.bin", "", 10, false).unwrap();
        let done_pub = insert(&conn, "https://a.example/done", "done.pdf", "", 10, false).unwrap();
        let active_priv =
            insert(&conn, "https://a.example/p-act", "pact.bin", "", 10, true).unwrap();
        let done_priv =
            insert(&conn, "https://a.example/p-done", "pdone.pdf", "", 10, true).unwrap();
        finish(&conn, done_pub, DownloadState::Completed, None, None).unwrap();
        finish(&conn, done_priv, DownloadState::Completed, None, None).unwrap();
        conn.execute(
            "UPDATE downloads SET started_at = 1000 WHERE id = ?1",
            [done_pub],
        )
        .unwrap();
        conn.execute(
            "UPDATE downloads SET started_at = 2000 WHERE id = ?1",
            [active_pub],
        )
        .unwrap();

        // record_file_size ignores non-positive sizes, wrong paths, and active rows.
        assert!(!record_file_size(&conn, done_pub, "done.pdf", 0).unwrap());
        assert!(!record_file_size(&conn, done_pub, "other.pdf", 50).unwrap());
        assert!(!record_file_size(&conn, active_pub, "act.bin", 50).unwrap());
        assert!(record_file_size(&conn, done_pub, "done.pdf", 50).unwrap());
        assert!(!record_file_size(&conn, done_pub, "done.pdf", 50).unwrap());

        // clear_range deletes only finished entries inside [from, to).
        assert_eq!(clear_range(&conn, 500, 3000).unwrap(), 1);
        assert!(get(&conn, done_pub).unwrap().is_none());
        assert!(get(&conn, active_pub).unwrap().is_some());

        // forget_private(false) leaves active private rows; true removes them too.
        assert_eq!(forget_private(&conn, false).unwrap(), 1);
        assert!(get(&conn, done_priv).unwrap().is_none());
        assert!(get(&conn, active_priv).unwrap().is_some());

        // mark_stale_interrupted transitions only active rows.
        assert_eq!(mark_stale_interrupted(&conn).unwrap(), 2);
        assert_eq!(active_count(&conn).unwrap(), 0);
        assert_eq!(
            get(&conn, active_pub).unwrap().unwrap().state,
            DownloadState::Interrupted
        );
        assert_eq!(forget_private(&conn, true).unwrap(), 1);
        assert!(get(&conn, active_priv).unwrap().is_none());
    }

    #[test]
    fn open_decision_reclassifies_from_path_ignoring_stale_danger_field() {
        let dl = Download {
            id: 1,
            url: "https://a.example/x".into(),
            path: r"C:\Downloads\innocent.exe. ".into(),
            mime: "application/pdf".into(),
            total_bytes: 10,
            received_bytes: 10,
            state: DownloadState::Completed,
            danger: Danger::Safe,
            error: None,
            started_at: 1,
            ended_at: Some(2),
            private: false,
            context: crate::tabs::DEFAULT_CONTEXT.into(),
        };
        assert_eq!(open_decision(&dl), OpenDecision::Confirm);
        let pending = Download {
            state: DownloadState::InProgress,
            path: r"C:\Downloads\report.pdf".into(),
            ..dl
        };
        assert_eq!(open_decision(&pending), OpenDecision::Refuse);
    }

    #[test]
    fn contains_folded_matches_unicode_yo_and_ascii_fast_path() {
        for (haystack, needle, expected) in [
            ("https://Example.COM/Report.PDF", "report.pdf", true),
            ("https://example.com/a", "", true),
            ("short", "much-longer-needle", false),
            ("C:\\Загрузки\\Отчёт.pdf", "отчет", true),
            ("C:\\Загрузки\\Ёлка.zip", "елка", true),
            ("C:\\Загрузки\\100%_ok.txt", "%_ok", true),
            ("C:\\Загрузки\\notes.txt", "отчёт", false),
        ] {
            assert_eq!(
                contains_folded(haystack, needle),
                expected,
                "{haystack:?} vs {needle:?}"
            );
            assert_eq!(
                contains_folded(haystack, needle),
                crate::history::fold(haystack).contains(needle)
            );
        }
    }

    #[test]
    fn recent_plan_uses_primary_key_lookup_for_missing_live_ids() {
        let conn = conn();
        let sql = format!(
            "EXPLAIN QUERY PLAN SELECT {QUALIFIED_COLUMNS} FROM json_each(?1) j
             CROSS JOIN downloads ON downloads.id = j.value
             WHERE downloads.private = ?2
               AND downloads.state IN ('in_progress', 'paused')"
        );
        let plan: String = conn
            .prepare(&sql)
            .unwrap()
            .query_map(params!["[1,2]", false], |row| row.get::<_, String>(3))
            .unwrap()
            .map(|r| r.unwrap())
            .collect::<Vec<_>>()
            .join(" | ");
        assert!(plan.contains("INTEGER PRIMARY KEY"), "{plan}");
        assert!(!plan.contains("downloads_private_started"), "{plan}");
    }

    #[test]
    fn list_before_large_filtered_search_pages_without_gaps() {
        let conn = conn();
        {
            let tx = conn.unchecked_transaction().unwrap();
            for i in 0..1_200i64 {
                let private = i % 10 == 0;
                let path = if i % 4 == 0 {
                    format!("/d/Отчёт_{i}.pdf")
                } else if i % 3 == 0 {
                    format!("/d/Report_{i}.PDF")
                } else {
                    format!("/d/other_{i}.bin")
                };
                insert(
                    &tx,
                    &format!("https://dl.example/{i}"),
                    &path,
                    "",
                    100,
                    private,
                )
                .unwrap();
            }
            // Force many rows to share the same timestamp to exercise cursor tie-breaking.
            tx.execute("UPDATE downloads SET started_at = 5000", [])
                .unwrap();
            tx.commit().unwrap();
        }
        let mut cursor = None;
        let mut seen = Vec::new();
        loop {
            let page = list_before(&conn, "отчет", 50, 0, false, cursor).unwrap();
            if page.is_empty() {
                break;
            }
            let last = page.last().unwrap();
            cursor = Some((last.started_at, last.id));
            seen.extend(page.into_iter().map(|d| d.id));
        }
        // i in 0..1200 with i % 4 == 0 (300 rows) minus i % 20 == 0 (60 private rows) = 240 rows.
        assert_eq!(seen.len(), 240);
        let mut sorted = seen.clone();
        sorted.sort_unstable();
        sorted.reverse();
        assert_eq!(seen, sorted);

        let ascii = list(&conn, "REPORT_", 1000, 0, false).unwrap();
        // i % 3 == 0 and i % 4 != 0 (300 rows) minus i % 30 == 0 and i % 4 != 0 (20 rows) = 280 rows.
        assert_eq!(ascii.len(), 280);
    }

    #[test]
    fn adversarial_states_bytes_ads_and_corrupt_text_columns_fail_closed() {
        assert_eq!(DownloadState::parse("completed"), DownloadState::Completed);
        for corrupt in ["", "COMPLETED", "unknown", "finished", "in_progress "] {
            assert_eq!(
                DownloadState::parse(corrupt),
                DownloadState::Interrupted,
                "{corrupt:?}"
            );
        }
        // NTFS ADS syntax fails closed as executable in classify_danger and strips ':' in sanitize_filename.
        assert_eq!(classify_danger("setup.exe::$DATA"), Danger::Executable);
        assert_eq!(sanitize_filename("setup.exe::$DATA"), "setup.exe__$DATA");

        let conn = conn();
        let id = insert(
            &conn,
            "https://example.org/file.pdf",
            "/d/file.pdf",
            "",
            100,
            false,
        )
        .unwrap();
        update_progress(&conn, id, i64::MIN, i64::MIN, DownloadState::Paused, None).unwrap();
        let row = get(&conn, id).unwrap().unwrap();
        assert_eq!((row.received_bytes, row.total_bytes), (0, 100));
        finish_with_bytes(
            &conn,
            id,
            DownloadState::Completed,
            Some("/d/renamed.exe"),
            None,
            i64::MIN,
            i64::MIN,
        )
        .unwrap();
        let finished = get(&conn, id).unwrap().unwrap();
        assert_eq!(finished.danger, Danger::Executable);
        assert_eq!(open_decision(&finished), OpenDecision::Confirm);
        assert!(recent(&conn, false, &[i64::MIN, -1, 0, id, id, i64::MAX])
            .unwrap()
            .iter()
            .all(|d| d.id == id));

        // Corrupt non-TEXT value in url column returns an error rather than panicking during filtered search.
        conn.execute("UPDATE downloads SET url = X'FF00' WHERE id = ?1", [id])
            .unwrap();
        assert!(list_before(&conn, "file", 10, 0, false, None).is_err());
    }

    #[test]
    fn list_filtered_and_page_delta_behave_accurately() {
        let conn = conn();
        let a = insert(&conn, "https://dl.example/a.pdf", "/d/a.pdf", "", 10, false).unwrap();
        let b = insert(&conn, "https://dl.example/b.zip", "/d/b.zip", "", 20, false).unwrap();
        let c = insert(&conn, "https://dl.example/.pdf", "/d/.pdf", "", 30, false).unwrap();
        conn.execute("UPDATE downloads SET started_at = 100", [])
            .unwrap();
        finish(&conn, a, DownloadState::Completed, None, None).unwrap();
        finish(&conn, b, DownloadState::Cancelled, None, None).unwrap();
        finish(&conn, c, DownloadState::Completed, None, None).unwrap();

        let pdf_filter = ListFilter {
            state: "completed".into(),
            extension: ".PDF".into(),
            oldest: true,
        };
        let rows = list_filtered(&conn, "", 10, 0, false, None, &pdf_filter).unwrap();
        // Dotfile ".pdf" has empty stem and is excluded from extension filter.
        assert_eq!(rows.iter().map(|d| d.id).collect::<Vec<_>>(), vec![a]);

        let active = insert(
            &conn,
            "https://dl.example/live.bin",
            "/d/live.bin",
            "",
            100,
            false,
        )
        .unwrap();
        let all = list(&conn, "", 10, 0, false).unwrap();
        let first_delta = page_delta(&all, &[]);
        assert_eq!(first_delta.len(), all.len());
        let a_entry = first_delta
            .iter()
            .find(|v| v.get("id").and_then(|x| x.as_i64()) == Some(a))
            .unwrap();
        let token = a_entry["cache_key"].as_str().unwrap().to_string();
        let second_delta = page_delta(&all, &[(a, token)]);
        // Unchanged terminal row `a` collapses to its bare numeric id; active row stays full JSON.
        assert!(second_delta.iter().any(|v| v.as_i64() == Some(a)));
        let active_entry = second_delta
            .iter()
            .find(|v| v.get("id").and_then(|x| x.as_i64()) == Some(active))
            .unwrap();
        assert!(active_entry.is_object());
    }

    #[test]
    fn active_download_delta_sends_only_bytes_until_metadata_changes() {
        let db = conn();
        let id = insert(
            &db,
            "https://example.org/a.zip",
            "/d/a.zip",
            "application/zip",
            100,
            false,
        )
        .unwrap();
        let mut items = list(&db, "", 10, 0, false).unwrap();
        let full = page_delta(&items, &[]);
        let known = [(id, full[0]["progress_key"].as_str().unwrap().to_string())];
        items[0].received_bytes = 42;
        let delta = page_delta(&items, &known);
        assert_eq!(delta[0], serde_json::json!({"progress":[id,42,100]}));
        let size = |v: &Vec<serde_json::Value>| serde_json::to_vec(v).unwrap().len();
        eprintln!("download full={} patch={}", size(&full), size(&delta));
        assert!(size(&delta) * 4 < size(&full));
        items[0].state = DownloadState::Paused;
        assert_eq!(page_delta(&items, &known)[0]["state"], "paused");
        items[0].state = DownloadState::InProgress;
        items[0].path.push_str(".part");
        assert_eq!(page_delta(&items, &known)[0]["path"], "/d/a.zip.part");
    }

    #[test]
    fn update_progress_skips_redundant_writes_and_persists_real_changes() {
        let conn = conn();
        let id = insert(&conn, "https://dl.example/f.bin", "/d/f.bin", "", 0, false).unwrap();
        let before = conn.total_changes();
        // Same received=0, total=0, state=InProgress, error=None must not write.
        update_progress(&conn, id, 0, 0, DownloadState::InProgress, None).unwrap();
        update_progress(&conn, id, -10, -5, DownloadState::InProgress, None).unwrap();
        assert_eq!(conn.total_changes(), before);

        // First real byte progress writes; repeating it skips.
        update_progress(&conn, id, 128, 1024, DownloadState::InProgress, None).unwrap();
        let after_first = conn.total_changes();
        assert_eq!(after_first, before + 1);
        update_progress(&conn, id, 128, 0, DownloadState::InProgress, None).unwrap();
        assert_eq!(conn.total_changes(), after_first);

        // Changing error or state writes; repeating identical paused row skips.
        update_progress(&conn, id, 128, 1024, DownloadState::Paused, Some("net")).unwrap();
        let after_pause = conn.total_changes();
        assert_eq!(after_pause, after_first + 1);
        update_progress(&conn, id, 128, 1024, DownloadState::Paused, Some("net")).unwrap();
        assert_eq!(conn.total_changes(), after_pause);
    }

    #[test]
    fn extension_filter_handles_compound_extensions_and_clear_range_respects_private() {
        let conn = conn();
        let a = insert(
            &conn,
            "https://dl.example/a",
            "/d/archive.tar.gz",
            "",
            1,
            false,
        )
        .unwrap();
        let b = insert(
            &conn,
            "https://dl.example/b",
            "/d/archive.tar.gz",
            "",
            1,
            true,
        )
        .unwrap();
        let c = insert(&conn, "https://dl.example/c", "/d/other.gz", "", 1, false).unwrap();
        finish(&conn, a, DownloadState::Completed, None, None).unwrap();
        finish(&conn, b, DownloadState::Completed, None, None).unwrap();
        finish(&conn, c, DownloadState::Completed, None, None).unwrap();

        let found = list_filtered(
            &conn,
            "",
            10,
            0,
            false,
            None,
            &ListFilter {
                extension: ".tar.gz".into(),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].id, a);

        // Clearing regular range must leave private row untouched.
        assert_eq!(clear_range_for_mode(&conn, false, 0, i64::MAX).unwrap(), 2);
        assert!(get(&conn, a).unwrap().is_none());
        assert!(get(&conn, c).unwrap().is_none());
        assert!(get(&conn, b).unwrap().is_some());
    }
}
