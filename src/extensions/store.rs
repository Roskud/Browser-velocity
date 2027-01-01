//! The extensions of a profile: a row each in the profile database, and a
//! directory of files each under `extensions/` of the profile.
//!
//! The directory of an installed version is written once and never changed:
//! the engine drops an extension whose files change under it. A new version
//! gets a new directory, and what nothing refers to any more is removed
//! ([`collect_garbage`]).

use std::{
    fs, io,
    path::{Path, PathBuf},
};

use base64::Engine;
use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;

use super::{id::is_valid_id, manifest::compare_versions, package::Package, permissions::Blocker};
use crate::storage::{self, now_ms};

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("this extension cannot be installed")]
    Blocked(Vec<Blocker>),
    #[error("the files of the extension could not be written ({0})")]
    Io(io::ErrorKind),
    #[error(
        "an extension of this identifier is installed whose identity was established differently"
    )]
    AnotherIdentity,
    /// `(installed, offered)`: the version just staged is older than the
    /// one already there - remove it first to go back to an older one on
    /// purpose, rather than this replacing it without saying so.
    #[error("the version offered ({1}) is older than the one installed ({0})")]
    OlderVersion(String, String),
    #[error(transparent)]
    Storage(#[from] storage::Error),
}

impl From<rusqlite::Error> for StoreError {
    fn from(err: rusqlite::Error) -> Self {
        StoreError::Storage(err.into())
    }
}

/// An installed extension, as the page that lists them is told.
#[derive(Serialize, Debug, Clone, PartialEq)]
pub struct Installed {
    pub id: String,
    pub name: String,
    pub version: String,
    pub description: String,
    pub enabled: bool,
    /// Shown on the toolbar (the rest are in its extensions menu).
    pub pinned: bool,
    /// The sites it may run on: `None` for every site its manifest asks
    /// for, or only these hosts (as the user chose).
    pub sites: Option<Vec<String>>,
    /// Name of the directory of the installed version, under the
    /// extension's own. Not told to pages.
    #[serde(skip)]
    pub directory: String,
    /// "crx", "zip" or "folder".
    pub origin: String,
    /// Where it was fetched from ("chrome_web_store"), if it was fetched.
    pub source: String,
    /// Its identifier was proven by its package's signature.
    pub verified: bool,
    pub manifest_version: u8,
    /// What it may do, as judged when it was installed.
    pub assessment: serde_json::Value,
    pub options_page: Option<String>,
    pub popup_page: Option<String>,
    /// Its icon as a `data:` address.
    pub icon: Option<String>,
    pub installed_at: i64,
    pub updated_at: i64,
}

/// An extension as the engine should have it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Wanted {
    pub id: String,
    pub directory: String,
    /// Where its files are.
    pub path: PathBuf,
    pub enabled: bool,
    /// The pages of its own the browser offers to open, relative to its
    /// directory: its settings, and the window its toolbar button shows.
    pub options_page: Option<String>,
    pub popup_page: Option<String>,
    /// The sites it may run on (see [`Installed::sites`]).
    pub sites: Option<Vec<String>>,
}

impl Wanted {
    /// The pages of its own the browser offers to open.
    pub fn pages(&self) -> impl Iterator<Item = &String> {
        self.options_page.iter().chain(self.popup_page.iter())
    }
}

/// Where the extensions of a profile are kept.
pub fn root_of(profile_dir: &Path) -> PathBuf {
    profile_dir.join("extensions")
}

const COLUMNS: &str =
    "id, name, version, description, enabled, directory, origin, source, verified,
    manifest_version, assessment, options_page, popup_page, icon, installed_at, updated_at, pinned,
    sites";

fn row_to_installed(row: &rusqlite::Row<'_>) -> rusqlite::Result<Installed> {
    read_installed(row, true)
}

fn read_installed(row: &rusqlite::Row<'_>, details: bool) -> rusqlite::Result<Installed> {
    Ok(Installed {
        id: row.get(0)?,
        name: row.get(1)?,
        version: row.get(2)?,
        description: row.get(3)?,
        enabled: row.get::<_, i64>(4)? != 0,
        directory: row.get(5)?,
        origin: row.get(6)?,
        source: row.get(7)?,
        verified: row.get::<_, i64>(8)? != 0,
        manifest_version: row.get::<_, i64>(9)?.clamp(0, 255) as u8,
        assessment: if details {
            serde_json::from_str(&row.get::<_, String>(10)?).unwrap_or(serde_json::Value::Null)
        } else {
            serde_json::Value::Null
        },
        options_page: row.get(11)?,
        popup_page: row.get(12)?,
        icon: row.get(13)?,
        installed_at: row.get(14)?,
        updated_at: row.get(15)?,
        pinned: row.get::<_, i64>(16)? != 0,
        sites: if details {
            row.get::<_, Option<String>>(17)?
                .and_then(|text| serde_json::from_str(&text).ok())
        } else {
            None
        },
    })
}

/// The installed extensions, by name.
pub fn list(conn: &Connection) -> storage::Result<Vec<Installed>> {
    let mut statement = conn.prepare_cached(&format!(
        "SELECT {COLUMNS} FROM extensions ORDER BY name COLLATE NOCASE, id"
    ))?;
    let rows = statement
        .query_map([], row_to_installed)?
        .collect::<rusqlite::Result<_>>()?;
    Ok(rows)
}

/// Display projection only. Engine and permission consumers always use list().
#[cfg(shell)]
pub(super) fn list_cards(
    conn: &Connection,
    expanded: &std::collections::HashSet<String>,
) -> storage::Result<Vec<Installed>> {
    if expanded.is_empty() {
        let mut statement = conn.prepare_cached(
            "SELECT id, name, version, description, enabled, directory, origin, source, verified,
             manifest_version, 'null', options_page, popup_page, icon, installed_at, updated_at,
             pinned, NULL FROM extensions ORDER BY name COLLATE NOCASE, id",
        )?;
        let rows = statement.query_map([], |row| read_installed(row, false))?;
        return Ok(rows.collect::<rusqlite::Result<_>>()?);
    }
    let ids = serde_json::to_string(&expanded.iter().collect::<Vec<_>>())
        .unwrap_or_else(|_| "[]".to_string());
    let mut statement = conn.prepare_cached(
        "SELECT id, name, version, description, enabled, directory, origin, source, verified,
         manifest_version,
         CASE WHEN EXISTS (SELECT 1 FROM json_each(?1) WHERE value = extensions.id)
              THEN assessment ELSE 'null' END,
         options_page, popup_page, icon, installed_at, updated_at, pinned,
         CASE WHEN EXISTS (SELECT 1 FROM json_each(?1) WHERE value = extensions.id)
              THEN sites ELSE NULL END
         FROM extensions ORDER BY name COLLATE NOCASE, id",
    )?;
    let rows = statement.query_map([ids], |row| {
        let id = row.get_ref(0)?.as_str().unwrap_or_default();
        read_installed(row, expanded.contains(id))
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Keep search off the window thread and avoid loading icon blobs and
/// permission assessments when the page already owns the cards.
pub fn matching_ids(
    conn: &Connection,
    text: &str,
    mode: &str,
    recent: bool,
    problem: impl Fn(&str) -> bool,
) -> storage::Result<Vec<String>> {
    let needle = crate::history::fold(text.trim());
    let order = if recent {
        "installed_at DESC,id"
    } else {
        "name COLLATE NOCASE,id"
    };
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT id,enabled,name,description FROM extensions ORDER BY {order}"
    ))?;
    let mut rows = stmt.query([])?;
    let mut ids = Vec::new();
    while let Some(row) = rows.next()? {
        let id = row.get_ref(0)?.as_str().unwrap_or_default();
        let enabled = row.get::<_, i64>(1)? != 0;
        let included = match mode {
            "enabled" => enabled,
            "disabled" => !enabled,
            "problem" => problem(id),
            _ => true,
        };
        if !included {
            continue;
        }
        if !needle.is_empty() && !id.contains(&needle) {
            let contains = |col: usize| -> rusqlite::Result<bool> {
                let field = row.get_ref(col)?.as_str().unwrap_or_default();
                Ok(crate::history::fold(field).contains(&needle))
            };
            if !contains(2)? && !contains(3)? {
                continue;
            }
        }
        ids.push(id.to_owned());
    }
    Ok(ids)
}

pub fn get(conn: &Connection, id: &str) -> storage::Result<Option<Installed>> {
    Ok(conn
        .prepare_cached(&format!("SELECT {COLUMNS} FROM extensions WHERE id = ?1"))?
        .query_row([id], row_to_installed)
        .optional()?)
}

pub fn exists(conn: &Connection, id: &str) -> storage::Result<bool> {
    Ok(conn
        .prepare_cached("SELECT EXISTS (SELECT 1 FROM extensions WHERE id = ?1)")?
        .query_row([id], |row| row.get::<_, i64>(0))?
        != 0)
}

/// Is there an extension that should run? The engine is started with
/// extensions allowed only then.
pub fn any_enabled(conn: &Connection) -> storage::Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM extensions WHERE enabled = 1)",
        [],
        |row| row.get::<_, i64>(0),
    )? != 0)
}

/// What the engine should have: every installed extension whose files are
/// where they should be.
pub fn wanted(conn: &Connection, root: &Path) -> storage::Result<Vec<Wanted>> {
    Ok(wanted_of(&list(conn)?, root))
}

/// The installed extensions as listed, with those the engine should have
/// (see [`wanted`]) - from one reading of the table. An extension whose files
/// are gone stays listed, to be removed or installed again.
pub fn installed_and_wanted(
    conn: &Connection,
    root: &Path,
) -> storage::Result<(Vec<Installed>, Vec<Wanted>)> {
    let installed = list(conn)?;
    let wanted = wanted_of(&installed, root);
    Ok((installed, wanted))
}

// Keep the full records in the UI list. The engine does not need another
// copy of icon data, descriptions or parsed permission assessments.
fn wanted_of(installed: &[Installed], root: &Path) -> Vec<Wanted> {
    installed
        .iter()
        .filter(|extension| is_valid_id(&extension.id) && is_directory_name(&extension.directory))
        .filter_map(|extension| {
            let path = root.join(&extension.id).join(&extension.directory);
            fs::symlink_metadata(path.join("manifest.json"))
                .is_ok_and(|meta| meta.file_type().is_file())
                .then(|| Wanted {
                    path,
                    options_page: extension.options_page.clone(),
                    popup_page: extension.popup_page.clone(),
                    id: extension.id.clone(),
                    directory: extension.directory.clone(),
                    enabled: extension.enabled,
                    sites: extension.sites.clone(),
                })
        })
        .collect()
}

/// Installed, enabled extensions missing from `wanted` - the ones
/// [`wanted_of`] silently left out because their files are no longer on
/// disk (its own doc comment says they "stay listed"; this is where that
/// shows). The engine is never even offered one of these, so it has
/// nothing to refuse - unlike a real engine refusal, nothing will ever
/// clear this on its own; it is only ever as fresh as the last read of the
/// installed extensions and their files.
pub fn files_missing_problems<'a>(
    installed: &'a [Installed],
    wanted: &'a [Wanted],
) -> impl Iterator<Item = (String, String)> + 'a {
    let present: std::collections::HashSet<_> = wanted.iter().map(|w| w.id.as_str()).collect();
    installed
        .iter()
        .filter(move |extension| extension.enabled && !present.contains(extension.id.as_str()))
        .map(|extension| (extension.id.clone(), "its files are missing".to_string()))
}

/// Names this module gives the directory of an installed version.
pub(super) fn is_directory_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
        && !name.starts_with('.')
}

fn new_directory_name(version: &str) -> String {
    directory_name_with_random(version, getrandom::fill)
}

/// `new_directory_name`'s own work, with the source of randomness passed in
/// so a failure of it can be exercised without needing the real RNG to
/// fail. On that failure the name must still not collide with one minted
/// moments before: a process-wide counter steps in, since the timestamp
/// alone repeats for as long as a millisecond lasts.
fn directory_name_with_random(
    version: &str,
    random_fill: impl FnOnce(&mut [u8]) -> Result<(), getrandom::Error>,
) -> String {
    static FALLBACK_COUNTER: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let mut random = [0u8; 4];
    if random_fill(&mut random).is_err() {
        random = FALLBACK_COUNTER
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            .to_be_bytes();
    }
    let random: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
    let version: String = version
        .chars()
        .filter(|c| c.is_ascii_digit() || *c == '.')
        .take(24)
        .collect();
    format!("{version}-{random}{:x}", now_ms() & 0xFFFF)
}

/// How an extension installed for the first time starts: switched on or
/// off, on the toolbar or in its menu. One that replaces an installed
/// version keeps what the user chose for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NewState {
    pub enabled: bool,
    pub pinned: bool,
}

impl Default for NewState {
    fn default() -> Self {
        NewState {
            enabled: true,
            pinned: true,
        }
    }
}

/// A package whose files are written into a directory of their own and
/// that is not recorded yet: everything its row needs, none of its files.
#[derive(Debug, Clone, PartialEq)]
pub struct Staged {
    pub id: String,
    /// The directory the files are in, under the extension's own.
    pub directory: String,
    name: String,
    version: String,
    description: String,
    origin: &'static str,
    source: String,
    verified: bool,
    manifest_version: u8,
    assessment: String,
    options_page: Option<String>,
    popup_page: Option<String>,
    icon: Option<String>,
    state: NewState,
}

/// A staged package once it is recorded.
#[derive(Debug, Clone, PartialEq)]
pub struct Recorded {
    pub installed: Installed,
    /// The directory of the version it replaced, whose files can go.
    pub replaced: Option<String>,
}

/// Writes the files of a package into a new directory of their own - on
/// whatever thread the caller is: an extension of thousands of files takes
/// a while, and the database's thread has other work. Nothing is recorded
/// and the engine is given nothing; until [`record`], the files are just
/// files no row refers to (and [`collect_garbage`] removes them at the next
/// start, should the browser stop before). An extension that may not be
/// installed is refused before anything is written.
///
/// `source` says where the package was fetched from, if it was.
pub fn stage(
    root: &Path,
    package: &Package,
    source: &str,
    state: NewState,
) -> Result<Staged, StoreError> {
    if !package.assessment.blockers.is_empty() {
        return Err(StoreError::Blocked(package.assessment.blockers.clone()));
    }
    debug_assert!(is_valid_id(&package.id));
    let directory = new_directory_name(&package.manifest.version);
    let written = root.join(&package.id).join(&directory);
    package
        .write_to(&written)
        .map_err(|err| StoreError::Io(err.kind()))?;
    // Windows of its own, if its code opens any - in the directory before
    // any engine is given it: it is never changed after.
    equip_for_windows(&package.id, &written);
    Ok(Staged {
        id: package.id.clone(),
        directory,
        name: package.name.clone(),
        version: package.manifest.version.clone(),
        description: package.description.clone(),
        origin: package.origin.as_str(),
        source: source.to_string(),
        verified: package.verified,
        manifest_version: package.manifest.manifest_version,
        assessment: serde_json::to_string(&package.assessment).unwrap_or_else(|_| "null".into()),
        options_page: package.manifest.options_page.clone(),
        popup_page: package.manifest.popup_page.clone(),
        icon: package.icon.as_ref().map(|(kind, image)| {
            format!(
                "data:{kind};base64,{}",
                base64::engine::general_purpose::STANDARD.encode(image)
            )
        }),
        state,
    })
}

/// Gives the extension at `dir` windows of its own if its code opens any
/// (`super::windows::equip`). An extension that cannot be given them is
/// installed all the same, as it was before.
fn equip_for_windows(id: &str, dir: &Path) -> bool {
    use super::windows::Equipped;
    match super::windows::equip(dir) {
        Ok(Equipped::Yes) => {
            tracing::info!(id, "the extension gets windows of its own");
            true
        }
        Ok(Equipped::NotWanted) => false,
        Ok(other) => {
            tracing::info!(
                id,
                ?other,
                "the extension opens windows, but cannot be given them"
            );
            false
        }
        Err(err) => {
            tracing::warn!(id, %err, "the extension could not be given windows of its own");
            false
        }
    }
}

/// The file under the extensions' root that says the extensions installed
/// before Velocity gave extensions windows of their own have been looked
/// at ([`equip_installed`]).
const WINDOWS_CHECKED: &str = ".windows-checked";

/// Gives the extensions installed before Velocity had windows for them what
/// one installed now gets ([`stage`]) - each in a new directory, a copy of
/// its own, since the directory an engine has is never changed under it:
/// the engines are given the new one as they are given a new version, and
/// keep the extension's data. Done once for a profile; returns the
/// identifiers given a new directory. Called only during exclusive profile
/// initialization, before installers or the cleanup worker can start.
pub fn equip_installed(conn: &Connection, root: &Path) -> storage::Result<Vec<String>> {
    if !root.is_dir() || root.join(WINDOWS_CHECKED).exists() {
        return Ok(Vec::new());
    }
    let mut moved = Vec::new();
    for extension in list(conn)? {
        if !is_valid_id(&extension.id) || !is_directory_name(&extension.directory) {
            continue;
        }
        let dir = root.join(&extension.id).join(&extension.directory);
        if dir.join(super::windows::BRIDGE_PAGE).exists() || !super::windows::wants_windows(&dir) {
            continue;
        }
        let directory = new_directory_name(&extension.version);
        let copy = root.join(&extension.id).join(&directory);
        if let Err(err) = copy_dir(&dir, &copy) {
            tracing::warn!(id = %extension.id, %err, "the extension could not be copied to be given windows");
            let _ = fs::remove_dir_all(&copy);
            continue;
        }
        if !equip_for_windows(&extension.id, &copy) {
            let _ = fs::remove_dir_all(&copy);
            continue;
        }
        let changed = conn.execute(
            "UPDATE extensions SET directory = ?1 WHERE id = ?2 AND directory = ?3",
            params![directory, extension.id, extension.directory],
        )?;
        if changed == 1 {
            moved.push(extension.id);
        } else {
            let _ = fs::remove_dir_all(&copy);
        }
    }
    if let Err(err) = fs::write(root.join(WINDOWS_CHECKED), b"") {
        tracing::warn!(%err, "cannot note that the extensions were looked at for windows");
    }
    Ok(moved)
}

/// Maximum directory recursion depth when cloning an installed extension tree.
const MAX_COPY_DEPTH: usize = 32;

/// Copies the directory `from` - files and folders, nothing else - to a
/// new one, `to`.
fn copy_dir(from: &Path, to: &Path) -> io::Result<()> {
    copy_dir_depth(from, to, 0)
}

fn copy_dir_depth(from: &Path, to: &Path, depth: usize) -> io::Result<()> {
    if depth > MAX_COPY_DEPTH {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "extension directory tree is too deep",
        ));
    }
    fs::create_dir(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        let target = to.join(entry.file_name());
        if kind.is_dir() {
            copy_dir_depth(&entry.path(), &target, depth + 1)?;
        } else if kind.is_file() {
            fs::copy(entry.path(), &target)?;
        }
    }
    Ok(())
}

/// Records a staged package: one short transaction, no files touched. An
/// extension of the same identifier is replaced, and stays enabled or
/// disabled, and on the toolbar or off it, as it was.
pub fn record(conn: &mut Connection, staged: &Staged) -> Result<Recorded, StoreError> {
    let tx = conn.transaction()?;
    let previous: Option<(String, bool, String)> = tx
        .query_row(
            "SELECT directory, verified, version FROM extensions WHERE id = ?1",
            [&staged.id],
            |row| Ok((row.get(0)?, row.get::<_, i64>(1)? != 0, row.get(2)?)),
        )
        .optional()?;
    // Identifiers of signed and unsigned packages never meet (see
    // `Package::assemble`). Should they ever: a package does not take the
    // place - and with it the stored data - of an extension whose identity
    // was established in another way.
    if previous
        .as_ref()
        .is_some_and(|(_, verified, _)| *verified != staged.verified)
    {
        return Err(StoreError::AnotherIdentity);
    }
    // Replacing with the same version (reinstalling it, say) is fine; going
    // back to an older one is not done silently - nothing here calls for
    // it, and `compare_versions` has had no caller that would.
    if let Some((_, _, installed)) = &previous {
        if compare_versions(&staged.version, installed) == std::cmp::Ordering::Less {
            return Err(StoreError::OlderVersion(
                installed.clone(),
                staged.version.clone(),
            ));
        }
    }
    tx.execute(
        "INSERT INTO extensions (id, name, version, description, enabled, directory, origin,
             source, verified, manifest_version, assessment, options_page, popup_page, icon,
             installed_at, updated_at, pinned)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?15, ?16)
         ON CONFLICT (id) DO UPDATE SET
             name = excluded.name, version = excluded.version,
             description = excluded.description, directory = excluded.directory,
             origin = excluded.origin, source = excluded.source,
             verified = excluded.verified, manifest_version = excluded.manifest_version,
             assessment = excluded.assessment, options_page = excluded.options_page,
             popup_page = excluded.popup_page, icon = excluded.icon,
             updated_at = excluded.updated_at",
        params![
            staged.id,
            staged.name,
            staged.version,
            staged.description,
            staged.state.enabled as i64,
            staged.directory,
            staged.origin,
            staged.source,
            staged.verified as i64,
            i64::from(staged.manifest_version),
            staged.assessment,
            staged.options_page,
            staged.popup_page,
            staged.icon,
            now_ms(),
            staged.state.pinned as i64,
        ],
    )?;
    tx.commit()?;
    let installed = get(conn, &staged.id)?.ok_or_else(|| {
        StoreError::Storage(storage::Error::Invalid("the extension is gone".into()))
    })?;
    Ok(Recorded {
        installed,
        replaced: previous
            .map(|(directory, _, _)| directory)
            .filter(|directory| *directory != staged.directory),
    })
}

/// Changes to the files of the installed extensions, one at a time: an
/// install writes a version, records it and removes the version it
/// replaced; a removal takes the row away and deletes the files. Neither
/// runs in the middle of the other - a removal would delete the files of a
/// version being written, and its install would then record a version whose
/// files are gone. Never taken on the database's thread: an install holds
/// it while it waits for that thread.
fn one_change_at_a_time() -> std::sync::MutexGuard<'static, ()> {
    static CHANGING: std::sync::Mutex<()> = std::sync::Mutex::new(());
    CHANGING
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Installs a package: [`stage`] where the caller is, then `record_with`
/// records it - on the database's own thread, typically ([`record`]). If
/// recording fails or is refused, the files written go again; once it
/// succeeds, so do the files of the version it replaced. One install or
/// removal at a time ([`one_change_at_a_time`]): the files of two are not
/// written side by side, and a removal asked for meanwhile waits.
pub fn install_with(
    root: &Path,
    package: &Package,
    source: &str,
    state: NewState,
    record_with: impl FnOnce(Staged) -> Result<Recorded, StoreError>,
) -> Result<Installed, StoreError> {
    let _one = one_change_at_a_time();
    let staged = stage(root, package, source, state)?;
    let written = root.join(&staged.id).join(&staged.directory);
    match record_with(staged) {
        Ok(recorded) => {
            // If the engine still holds files of the version it replaces
            // open, this fails now and the directory goes at the next start.
            if let Some(previous) = recorded
                .replaced
                .filter(|previous| is_directory_name(previous))
            {
                let _ = fs::remove_dir_all(root.join(&recorded.installed.id).join(previous));
            }
            Ok(recorded.installed)
        }
        Err(err) => {
            let _ = fs::remove_dir_all(&written);
            // And the extension's own directory, if that leaves it empty
            // (an extension that was not installed before).
            if let Some(parent) = written.parent() {
                let _ = fs::remove_dir(parent);
            }
            Err(err)
        }
    }
}

/// Installs a package, recording it on `conn` where the caller is: for
/// callers that have the database to themselves.
pub fn install(
    conn: &mut Connection,
    root: &Path,
    package: &Package,
    source: &str,
) -> Result<Installed, StoreError> {
    install_with(root, package, source, NewState::default(), |staged| {
        record(conn, &staged)
    })
}

/// The most sites one extension may be limited to, and the longest name.
pub const MAX_SITES: usize = 500;
const MAX_SITE_LEN: usize = 253;

/// A host as the user names a site for an extension: lower case, without a
/// scheme, path or port; `*.` before it for its subdomains too. `None` for
/// anything else.
pub fn site_host(text: &str) -> Option<String> {
    let text = text.trim().to_ascii_lowercase();
    let text = text
        .split_once("://")
        .map_or(text.as_str(), |(_, rest)| rest)
        .split(['/', '?', '#'])
        .next()
        .unwrap_or("");
    let text = text.rsplit_once(':').map_or(text, |(host, port)| {
        if port.chars().all(|c| c.is_ascii_digit()) {
            host
        } else {
            text
        }
    });
    let (wild, host) = match text.strip_prefix("*.") {
        Some(host) => (true, host),
        None => (false, text),
    };
    let host = host.trim_end_matches('.');
    let valid = !host.is_empty()
        && host.len() <= MAX_SITE_LEN
        && host.contains('.')
        && host.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        });
    valid.then(|| {
        if wild {
            format!("*.{host}")
        } else {
            host.to_string()
        }
    })
}

/// Sets the sites an extension may run on: `None` for every site. False if
/// there is none of that identifier.
pub fn set_sites(conn: &Connection, id: &str, sites: Option<&[String]>) -> storage::Result<bool> {
    let text = sites.map(|sites| serde_json::Value::from(sites.to_vec()).to_string());
    Ok(conn.execute(
        "UPDATE extensions SET sites = ?2, updated_at = ?3 WHERE id = ?1",
        params![id, text, now_ms()],
    )? > 0)
}

/// Enables or disables an extension. False if there is none of that
/// identifier.
pub fn set_enabled(conn: &Connection, id: &str, enabled: bool) -> storage::Result<bool> {
    Ok(conn.execute(
        "UPDATE extensions SET enabled = ?2, updated_at = ?3 WHERE id = ?1",
        params![id, enabled as i64, now_ms()],
    )? > 0)
}

/// Pins an extension to the toolbar or takes it off. False if there is none
/// of that identifier.
pub fn set_pinned(conn: &Connection, id: &str, pinned: bool) -> storage::Result<bool> {
    Ok(conn.execute(
        "UPDATE extensions SET pinned = ?2 WHERE id = ?1",
        params![id, pinned as i64],
    )? > 0)
}

/// Takes the row of an extension away; its files are the caller's to
/// remove ([`remove_with`]). False if there was none.
pub fn forget(conn: &Connection, id: &str) -> storage::Result<bool> {
    Ok(conn.execute("DELETE FROM extensions WHERE id = ?1", [id])? > 0)
}

/// Removes an extension: `forget` takes its row away - on the database's
/// own thread, typically ([`forget`]) - and its files go, where the caller
/// is: thousands of them take a while. An install under way finishes
/// first ([`one_change_at_a_time`]): the version it writes is recorded,
/// then removed with the rest - never deleted half-written under it. Not
/// on the database's thread, which that install may be waiting for. False
/// if there was none.
pub fn remove_with(
    root: &Path,
    id: &str,
    forget: impl FnOnce() -> storage::Result<bool>,
) -> storage::Result<bool> {
    let _one = one_change_at_a_time();
    let removed = forget()?;
    if removed && is_valid_id(id) {
        // If the engine holds files open, they go at the next start.
        let _ = fs::remove_dir_all(root.join(id));
    }
    Ok(removed)
}

/// Removes an extension on `conn`, where the caller is - the database's
/// thread too, as it waits for nothing: its row, and the files of the
/// version the row named. A version being written meanwhile is left whole
/// (its install records it afterwards), and the extension's own directory
/// goes only if that leaves it empty; what else is in it goes at the next
/// start ([`collect_garbage`]). False if there was none.
pub fn remove(conn: &Connection, root: &Path, id: &str) -> storage::Result<bool> {
    let directory: Option<String> = conn
        .query_row(
            "SELECT directory FROM extensions WHERE id = ?1",
            [id],
            |row| row.get(0),
        )
        .optional()?;
    let removed = forget(conn, id)?;
    if removed && is_valid_id(id) {
        if let Some(directory) = directory.filter(|directory| is_directory_name(directory)) {
            // If the engine holds files open, they go at the next start.
            let _ = fs::remove_dir_all(root.join(id).join(directory));
        }
        let _ = fs::remove_dir(root.join(id));
    }
    Ok(removed)
}

/// The file in the data directory of a web engine that says which version
/// of each extension that engine was last given.
const SYNCED_FILE: &str = "velocity-extensions.json";
const MAX_SYNCED_BYTES: u64 = 1024 * 1024;

/// Which directory of each extension the engine with the data directory
/// `engine_dir` was last given, by identifier. Empty if nothing is known.
pub fn read_synced(engine_dir: &Path) -> std::collections::HashMap<String, String> {
    use io::Read;
    let Ok(file) = fs::File::open(engine_dir.join(SYNCED_FILE)) else {
        return std::collections::HashMap::new();
    };
    let Ok(meta) = file.metadata() else {
        return std::collections::HashMap::new();
    };
    if meta.len() > MAX_SYNCED_BYTES {
        return std::collections::HashMap::new();
    }
    let mut bytes = Vec::new();
    if file
        .take(MAX_SYNCED_BYTES.saturating_add(1))
        .read_to_end(&mut bytes)
        .is_err()
    {
        return std::collections::HashMap::new();
    }
    let Ok(len) = u64::try_from(bytes.len()) else {
        return std::collections::HashMap::new();
    };
    if len > MAX_SYNCED_BYTES {
        return std::collections::HashMap::new();
    }
    serde_json::from_slice(&bytes).unwrap_or_default()
}

/// Records what an engine has been given. The engine's data directory is
/// made if it is not there yet: the first plan of an engine is written down
/// before the engine has started and made it. Written via a sibling temp file
/// and renamed into place so a crash mid-write cannot leave a truncated file.
pub fn write_synced(engine_dir: &Path, synced: &std::collections::HashMap<String, String>) {
    use io::Write;
    let Ok(text) = serde_json::to_vec(synced) else {
        return;
    };
    let _ = fs::create_dir_all(engine_dir);
    let path = engine_dir.join(SYNCED_FILE);
    let tmp = engine_dir.join(format!("{SYNCED_FILE}.tmp"));
    let written = (|| -> io::Result<()> {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&tmp)?;
        file.write_all(&text)?;
        file.flush()?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp, &path)?;
        Ok(())
    })();
    if written.is_err() {
        let _ = fs::remove_file(&tmp);
    }
}

/// The record to keep while an engine carries out a plan: the record as it
/// was, and every extension the plan gives it - so that, should the
/// engine's answer never come (the view it was asked through went away),
/// they are still known as the browser's to take away later. One the
/// record did not have is written down with no directory: it is given to
/// the engine again next time, until the engine has said it has it.
pub fn synced_ahead<'a>(
    previous: &std::collections::HashMap<String, String>,
    given: impl IntoIterator<Item = &'a str>,
) -> std::collections::HashMap<String, String> {
    let mut ahead = previous.clone();
    for id in given {
        ahead.entry(id.to_string()).or_default();
    }
    ahead
}

/// The record of an engine after it answered a plan. It is updated, not
/// rebuilt: other plans may have written to it since this one was made (a
/// plan waiting behind this one writes ahead; an answer can come late).
/// What this plan learnt goes in: an extension of the plan the engine has
/// now is recorded with the directory it was `given` from, and one the
/// engine removed goes. An extension the plan knew of - it was in the
/// record the plan was made from (`known`) or among those it gave - that
/// the engine neither listed, nor has now, nor refused, is not there any
/// more and goes too. Everything else stays: an extension the engine refused
/// to remove is still the browser's to remove later, and one it refused to
/// take in a new version keeps the record of the old one, so that it is
/// given again.
pub fn synced_after(
    previous: &std::collections::HashMap<String, String>,
    known: &[String],
    given: &std::collections::HashMap<String, String>,
    report: &super::EngineReport,
) -> std::collections::HashMap<String, String> {
    let mut synced = previous.clone();
    for (id, _) in &report.present {
        if let Some(directory) = given.get(id) {
            synced.insert(id.clone(), directory.clone());
        }
    }
    for id in &report.removed {
        synced.remove(id);
    }
    let still_there: std::collections::HashSet<&str> = report
        .listed
        .iter()
        .map(String::as_str)
        .chain(report.present.iter().map(|(id, _)| id.as_str()))
        .chain(report.refused.iter().map(|(id, _)| id.as_str()))
        .collect();
    for id in known.iter().chain(given.keys()) {
        if !still_there.contains(id.as_str()) {
            synced.remove(id);
        }
    }
    synced
}

/// Removes directories under `root` that no installed extension refers to:
/// replaced versions and removed extensions whose files were in use. Only
/// directories of the two shapes this module creates are touched. Returns
/// how many were removed.
/// Run on a separate worker, never on the database thread. Acquire the
/// installer lock *before* reading the current directories. A staged version
/// has no row yet, and the installer itself is waiting on the database.
pub fn collect_garbage(db: &storage::Db, root: &Path) -> storage::Result<usize> {
    if !root.is_dir() {
        return Ok(0);
    }
    let _one = one_change_at_a_time();
    let installed = db.call(|conn| installed_directories(conn))?;
    Ok(remove_unused(root, &installed))
}

fn installed_directories(
    conn: &Connection,
) -> storage::Result<std::collections::HashMap<String, String>> {
    let mut statement = conn.prepare("SELECT id, directory FROM extensions")?;
    let rows = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn remove_unused(root: &Path, installed: &std::collections::HashMap<String, String>) -> usize {
    let mut removed = 0;
    let children = |dir: &Path| -> Vec<(String, PathBuf)> {
        fs::read_dir(dir)
            .map(|entries| {
                entries
                    .filter_map(Result::ok)
                    .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
                    .filter_map(|entry| {
                        Some((entry.file_name().to_str()?.to_string(), entry.path()))
                    })
                    .collect()
            })
            .unwrap_or_default()
    };
    for (id, path) in children(root) {
        if !is_valid_id(&id) {
            continue;
        }
        match installed.get(&id) {
            None => {
                if fs::remove_dir_all(&path).is_ok() {
                    removed += 1;
                }
            }
            Some(current) => {
                for (directory, path) in children(&path) {
                    if &directory != current
                        && is_directory_name(&directory)
                        && fs::remove_dir_all(&path).is_ok()
                    {
                        removed += 1;
                    }
                }
            }
        }
    }
    removed
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        extensions::{
            crx::testkit::Signer,
            package::testkit::{files, signed, MANIFEST},
            zip::testkit::archive,
        },
        storage::{open_memory_connection, PROFILE_SCHEMA},
    };

    fn cleanup_fixture(conn: &Connection, root: &Path) -> storage::Result<usize> {
        Ok(remove_unused(root, &installed_directories(conn)?))
    }

    fn conn() -> Connection {
        open_memory_connection(&PROFILE_SCHEMA).unwrap()
    }

    fn package(manifest: &str) -> Package {
        Package::from_bytes(&signed(manifest, &Signer::rsa()), &["en"]).unwrap()
    }

    #[test]
    fn an_installed_extension_is_recorded_with_its_files() {
        let dir = tempfile::tempdir().unwrap();
        let root = root_of(dir.path());
        let mut conn = conn();
        assert!(list(&conn).unwrap().is_empty());
        assert!(!any_enabled(&conn).unwrap());
        assert!(wanted(&conn, &root).unwrap().is_empty());

        let package = package(MANIFEST);
        let installed = install(&mut conn, &root, &package, "chrome_web_store").unwrap();
        assert_eq!(installed.id, Signer::rsa().id());
        assert_eq!(installed.name, "Sample extension");
        assert_eq!(installed.version, "1.2.3");
        assert!(installed.enabled && installed.verified);
        assert_eq!(
            (installed.origin.as_str(), installed.source.as_str()),
            ("crx", "chrome_web_store")
        );
        assert_eq!(installed.manifest_version, 3);
        assert_eq!(installed.options_page.as_deref(), Some("options.html"));
        assert_eq!(installed.popup_page.as_deref(), Some("popup.html"));
        assert!(installed
            .icon
            .as_deref()
            .unwrap()
            .starts_with("data:image/png;base64,"));
        assert_eq!(
            installed.assessment["warnings"],
            serde_json::json!(["tabs"])
        );
        assert_eq!(list(&conn).unwrap(), std::slice::from_ref(&installed));
        assert!(any_enabled(&conn).unwrap());

        let wanted_now = wanted(&conn, &root).unwrap();
        assert_eq!(wanted_now.len(), 1);
        assert_eq!(
            wanted_now[0].path,
            root.join(&installed.id).join(&installed.directory)
        );
        assert!(wanted_now[0].path.join("content.js").is_file());
        assert!(wanted_now[0].enabled);
        assert_eq!(wanted_now[0].options_page.as_deref(), Some("options.html"));
        assert_eq!(wanted_now[0].popup_page.as_deref(), Some("popup.html"));
        assert_eq!(
            wanted_now[0].pages().collect::<Vec<_>>(),
            ["options.html", "popup.html"]
        );

        // What a page is told has no directory in it.
        let told = serde_json::to_value(&installed).unwrap();
        assert!(told.get("directory").is_none());
        assert!(!told.to_string().contains(&installed.directory));
    }

    #[test]
    fn an_extension_that_opens_windows_gets_them_when_installed_and_after() {
        let dir = tempfile::tempdir().unwrap();
        let root = root_of(dir.path());
        let mut conn = conn();
        // Installed now: its directory has Velocity's files from the start.
        use crate::extensions::zip::testkit::File;
        let files = [
            File::new("manifest.json", MANIFEST.as_bytes()),
            File::new("content.js", b"document.title += ' [ext]';"),
            File::new("worker.js", b"chrome.windows.create({ url: 'popup.html' });"),
            File::new("popup.html", b"<!doctype html><title>popup</title>"),
            File::new("options.html", b"<!doctype html><title>options</title>"),
            File::stored("icons/48.png", &[0x89, b'P', b'N', b'G', 1, 2, 3]),
            File::new(
                "_locales/en/messages.json",
                br#"{"name": {"message": "Opens windows"}, "description": {"message": "Does little."}}"#,
            ),
        ];
        let bytes = crate::extensions::crx::testkit::package(
            &archive(&files),
            &Signer::rsa(),
            &[&Signer::ecdsa()],
        );
        let package = Package::from_bytes(&bytes, &["en"]).unwrap();
        let installed = install(&mut conn, &root, &package, "").unwrap();
        let path = root.join(&installed.id).join(&installed.directory);
        assert!(path.join(super::super::windows::BRIDGE_PAGE).is_file());
        // Nothing to do for it after.
        assert!(equip_installed(&conn, &root).unwrap().is_empty());
    }

    #[test]
    fn extensions_installed_before_get_windows_in_a_new_directory_once() {
        let dir = tempfile::tempdir().unwrap();
        let root = root_of(dir.path());
        let mut conn = conn();
        let installed = install(&mut conn, &root, &package(MANIFEST), "").unwrap();
        let old = root.join(&installed.id).join(&installed.directory);
        // As an earlier version of the browser left it: code that opens
        // windows, and none of Velocity's files.
        fs::write(old.join("worker.js"), "chrome.windows.getCurrent();").unwrap();
        let _ = fs::remove_file(root.join(WINDOWS_CHECKED));
        let manifest_before = fs::read(old.join("manifest.json")).unwrap();
        assert_eq!(
            equip_installed(&conn, &root).unwrap(),
            std::slice::from_ref(&installed.id)
        );
        // The directory the engine has is left as it was.
        assert_eq!(
            fs::read(old.join("manifest.json")).unwrap(),
            manifest_before
        );
        assert!(!old.join(super::super::windows::DIR).exists());
        let now = get(&conn, &installed.id).unwrap().unwrap();
        assert_ne!(now.directory, installed.directory);
        let new = root.join(&now.id).join(&now.directory);
        assert!(new.join(super::super::windows::BRIDGE_PAGE).is_file());
        assert!(new.join("content.js").is_file());
        assert_eq!(now.enabled, installed.enabled);
        // Once a profile.
        fs::write(new.join("velocity").join("bridge.html"), "").unwrap();
        assert!(equip_installed(&conn, &root).unwrap().is_empty());
        // The old directory goes at the next start.
        assert_eq!(cleanup_fixture(&conn, &root).unwrap(), 1);
        assert!(!old.exists() && new.exists());
    }

    #[test]
    fn a_new_version_replaces_the_old_one_and_keeps_its_state() {
        let dir = tempfile::tempdir().unwrap();
        let root = root_of(dir.path());
        let mut conn = conn();
        let first = install(&mut conn, &root, &package(MANIFEST), "").unwrap();
        // Installed on the toolbar; the user takes it off.
        assert!(first.pinned);
        assert!(set_pinned(&conn, &first.id, false).unwrap());
        assert!(!set_pinned(&conn, &"z".repeat(32), false).unwrap());
        assert!(set_enabled(&conn, &first.id, false).unwrap());
        assert!(!any_enabled(&conn).unwrap());

        let newer = MANIFEST.replace("1.2.3", "1.3.0");
        let second = install(&mut conn, &root, &package(&newer), "").unwrap();
        assert_eq!(second.id, first.id);
        assert_eq!(second.version, "1.3.0");
        assert_ne!(second.directory, first.directory);
        // Disabled before, disabled still; off the toolbar still; installed
        // when it first was.
        assert!(!second.enabled);
        assert!(!second.pinned);
        assert_eq!(second.installed_at, first.installed_at);
        assert_eq!(list(&conn).unwrap().len(), 1);
        // The old version's files are gone, the new one's are there.
        assert!(!root.join(&first.id).join(&first.directory).exists());
        assert!(root
            .join(&second.id)
            .join(&second.directory)
            .join("manifest.json")
            .is_file());
        // Disabled extensions are still the engine's to know about.
        let wanted_now = wanted(&conn, &root).unwrap();
        assert_eq!(wanted_now.len(), 1);
        assert!(!wanted_now[0].enabled);
    }

    #[test]
    fn an_older_version_does_not_quietly_replace_a_newer_one() {
        let dir = tempfile::tempdir().unwrap();
        let root = root_of(dir.path());
        let mut conn = conn();
        let newer = MANIFEST.replace("1.2.3", "1.3.0");
        let first = install(&mut conn, &root, &package(&newer), "").unwrap();

        let err = install(&mut conn, &root, &package(MANIFEST), "").unwrap_err();
        let StoreError::OlderVersion(installed, offered) = err else {
            panic!("not refused as an older version: {err:?}");
        };
        assert_eq!((installed.as_str(), offered.as_str()), ("1.3.0", "1.2.3"));
        // Neither its row nor its just-written files were touched.
        assert_eq!(list(&conn).unwrap(), std::slice::from_ref(&first));
        assert!(root
            .join(&first.id)
            .join(&first.directory)
            .join("manifest.json")
            .is_file());

        // The same version again - a plain reinstall - still goes through.
        let same = install(&mut conn, &root, &package(&newer), "").unwrap();
        assert_eq!(same.version, "1.3.0");
    }

    #[test]
    fn an_extension_that_is_refused_leaves_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let root = root_of(dir.path());
        let mut conn = conn();
        let refused = MANIFEST.replace("\"tabs\"", "\"proxy\"");
        let failure = install(&mut conn, &root, &package(&refused), "").unwrap_err();
        assert!(
            matches!(failure, StoreError::Blocked(ref blockers) if blockers == &[Blocker::ProxyPermission])
        );
        assert!(list(&conn).unwrap().is_empty());
        assert!(!root.exists());
    }

    #[test]
    fn the_files_are_written_before_the_row_and_apart_from_it() {
        let dir = tempfile::tempdir().unwrap();
        let root = root_of(dir.path());
        let mut conn = conn();
        let package = package(MANIFEST);
        let staged = stage(&root, &package, "edge_addons", NewState::default()).unwrap();
        let files = root.join(&staged.id).join(&staged.directory);
        // Written, and nothing knows of them yet.
        assert!(files.join("manifest.json").is_file());
        assert!(list(&conn).unwrap().is_empty());
        assert!(wanted(&conn, &root).unwrap().is_empty());
        // Recorded, the files as they were.
        let recorded = record(&mut conn, &staged).unwrap();
        assert_eq!(recorded.replaced, None);
        assert_eq!(recorded.installed.directory, staged.directory);
        assert_eq!(recorded.installed.source, "edge_addons");
        assert_eq!(
            wanted(&conn, &root).unwrap()[0].path,
            root.join(&staged.id).join(&staged.directory)
        );
        // The next version says which one it replaced.
        let newer = stage(
            &root,
            &self::package(&MANIFEST.replace("1.2.3", "1.3.0")),
            "",
            NewState::default(),
        )
        .unwrap();
        assert_eq!(
            record(&mut conn, &newer).unwrap().replaced,
            Some(staged.directory.clone())
        );
    }

    #[test]
    fn startup_cleanup_does_not_remove_an_install_waiting_to_be_recorded() {
        let dir = tempfile::tempdir().unwrap();
        let root = root_of(dir.path());
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join(WINDOWS_CHECKED), b"").unwrap();
        let db = storage::Db::open_in_memory(&PROFILE_SCHEMA).unwrap();
        let (started, waiting) = std::sync::mpsc::channel();
        let (released, proceed) = std::sync::mpsc::channel();
        let installing = {
            let (db, root) = (db.clone(), root.clone());
            std::thread::spawn(move || {
                install_with(
                    &root,
                    &package(MANIFEST),
                    "local",
                    NewState::default(),
                    |staged| {
                        let manifest = root
                            .join(&staged.id)
                            .join(&staged.directory)
                            .join("manifest.json");
                        started.send(manifest).unwrap();
                        proceed.recv().unwrap();
                        db.call(move |conn| Ok(record(conn, &staged)))?
                    },
                )
                .unwrap()
            })
        };
        let manifest = waiting.recv().unwrap();
        assert!(manifest.is_file());
        let (done, finished) = std::sync::mpsc::channel();
        let cleanup = {
            let (db, root) = (db.clone(), root.clone());
            std::thread::spawn(move || {
                let removed = collect_garbage(&db, &root).unwrap();
                done.send(removed).unwrap();
            })
        };
        // Release the writer even if cleanup correctly waits for it.
        let early = finished
            .recv_timeout(std::time::Duration::from_millis(150))
            .ok();
        released.send(()).unwrap();
        let installed = installing.join().unwrap();
        cleanup.join().unwrap();
        assert!(manifest.is_file(), "the extension lost its staged manifest");
        assert_eq!(early.unwrap_or_else(|| finished.recv().unwrap()), 0);
        let wanted = db.call(move |conn| wanted(conn, &root)).unwrap();
        assert_eq!(wanted[0].id, installed.id);
    }

    /// While the database's thread is busy with something else, the files
    /// of an extension are written all the same: only the short record
    /// waits for it.
    #[test]
    fn installing_writes_the_files_without_the_database_thread() {
        let dir = tempfile::tempdir().unwrap();
        let root = root_of(dir.path());
        let db = crate::storage::Db::open_in_memory(&PROFILE_SCHEMA).unwrap();
        let (release, busy) = std::sync::mpsc::channel::<()>();
        db.spawn(
            move |_| {
                let _ = busy.recv();
                Ok(())
            },
            |_: crate::storage::Result<()>| {},
        );
        let package = package(MANIFEST);
        let id = package.id.clone();
        let installing = {
            let (db, root) = (db.clone(), root.clone());
            std::thread::spawn(move || {
                install_with(&root, &package, "", NewState::default(), |staged| {
                    db.call(move |conn| Ok(record(conn, &staged)))?
                })
            })
        };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let written = || {
            fs::read_dir(root.join(&id))
                .map(|mut entries| entries.next().is_some())
                .unwrap_or(false)
        };
        while !written() {
            assert!(
                std::time::Instant::now() < deadline,
                "the files wait for the database's thread"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(!installing.is_finished());
        release.send(()).unwrap();
        let installed = installing.join().unwrap().unwrap();
        assert_eq!(installed.id, id);
        assert_eq!(db.call(|conn| Ok(list(conn)?.len())).unwrap(), 1);
    }

    #[test]
    fn a_record_that_fails_leaves_no_files() {
        let dir = tempfile::tempdir().unwrap();
        let root = root_of(dir.path());
        let package = package(MANIFEST);
        let mut seen = None;
        let failure = install_with(&root, &package, "", NewState::default(), |staged| {
            seen = Some(root.join(&staged.id).join(&staged.directory));
            assert!(seen.as_ref().unwrap().join("manifest.json").is_file());
            Err(StoreError::AnotherIdentity)
        })
        .unwrap_err();
        assert!(matches!(failure, StoreError::AnotherIdentity));
        assert!(!seen.unwrap().exists());
        assert!(!root.join(&package.id).exists());
        // A package that is refused is refused before anything is written.
        let refused = self::package(&MANIFEST.replace("\"tabs\"", "\"proxy\""));
        let failure = install_with(&root, &refused, "", NewState::default(), |_| {
            panic!("nothing is recorded")
        })
        .unwrap_err();
        assert!(matches!(failure, StoreError::Blocked(_)));
        assert!(!root.join(&refused.id).exists());
    }

    #[test]
    fn a_new_extension_starts_as_asked_and_a_new_version_keeps_what_the_user_chose() {
        let dir = tempfile::tempdir().unwrap();
        let root = root_of(dir.path());
        let mut conn = conn();
        let off = NewState {
            enabled: false,
            pinned: false,
        };
        let first = install_with(
            &root,
            &package(MANIFEST),
            "chrome_web_store",
            off,
            |staged| record(&mut conn, &staged),
        )
        .unwrap();
        assert!(!first.enabled && !first.pinned);
        assert!(!any_enabled(&conn).unwrap());
        // An update asked to start on does not switch on what the user
        // left off.
        let newer = package(&MANIFEST.replace("1.2.3", "2.0"));
        let second = install_with(&root, &newer, "", NewState::default(), |staged| {
            record(&mut conn, &staged)
        })
        .unwrap();
        assert_eq!(second.version, "2.0");
        assert!(!second.enabled && !second.pinned);
        // The replaced version's files are gone.
        assert!(!root.join(&first.id).join(&first.directory).exists());
        // Nor does one asked to start off switch off what the user switched
        // on (an import from a browser where it is off): it stays on, on
        // the toolbar - and the record says it took the place of another.
        assert!(set_enabled(&conn, &first.id, true).unwrap());
        assert!(set_pinned(&conn, &first.id, true).unwrap());
        let newest = stage(&root, &package(&MANIFEST.replace("1.2.3", "2.1")), "", off).unwrap();
        let recorded = record(&mut conn, &newest).unwrap();
        assert_eq!(recorded.replaced, Some(second.directory.clone()));
        assert_eq!(recorded.installed.version, "2.1");
        assert!(recorded.installed.enabled && recorded.installed.pinned);
    }

    #[test]
    fn removing_takes_the_row_and_the_files() {
        let dir = tempfile::tempdir().unwrap();
        let root = root_of(dir.path());
        let mut conn = conn();
        let installed = install(&mut conn, &root, &package(MANIFEST), "").unwrap();
        let other = Package::from_bytes(&archive(&files(MANIFEST)), &["en"]).unwrap();
        let other = install(&mut conn, &root, &other, "").unwrap();
        assert_ne!(installed.id, other.id);
        assert_eq!((other.origin.as_str(), other.verified), ("zip", false));

        assert!(remove(&conn, &root, &installed.id).unwrap());
        assert!(!remove(&conn, &root, &installed.id).unwrap());
        assert!(!remove(&conn, &root, "../../somewhere").unwrap());
        assert!(!root.join(&installed.id).exists());
        assert_eq!(list(&conn).unwrap(), std::slice::from_ref(&other));
        assert!(root.join(&other.id).join(&other.directory).is_dir());
        assert!(!set_enabled(&conn, &installed.id, true).unwrap());
        assert!(get(&conn, &installed.id).unwrap().is_none());
    }

    /// The user removes an extension while a new version of it is being
    /// written (an update, or an import of an extension Velocity has): the
    /// removal waits for that install, then removes everything - it never
    /// deletes the files being written, for the install to record a version
    /// whose files are gone.
    #[test]
    fn a_removal_waits_for_the_version_being_written_and_then_removes_it() {
        use std::{
            sync::mpsc,
            thread,
            time::{Duration, Instant},
        };
        let dir = tempfile::tempdir().unwrap();
        let root = root_of(dir.path());
        let db = crate::storage::Db::open_in_memory(&PROFILE_SCHEMA).unwrap();
        let first = {
            let db = db.clone();
            install_with(
                &root,
                &package(MANIFEST),
                "",
                NewState::default(),
                |staged| db.call(move |conn| Ok(record(conn, &staged)))?,
            )
            .unwrap()
        };
        let id = first.id.clone();
        // Version 1.3.0 is written; its row waits until the test says so.
        let (staged_tx, staged_rx) = mpsc::channel::<PathBuf>();
        let (go_tx, go_rx) = mpsc::channel::<()>();
        let installing = {
            let (db, root) = (db.clone(), root.clone());
            let newer = package(&MANIFEST.replace("1.2.3", "1.3.0"));
            thread::spawn(move || {
                install_with(&root, &newer, "", NewState::default(), |staged| {
                    let _ = staged_tx.send(root.join(&staged.id).join(&staged.directory));
                    let _ = go_rx.recv();
                    db.call(move |conn| Ok(record(conn, &staged)))?
                })
            })
        };
        let written = staged_rx.recv_timeout(Duration::from_secs(10)).unwrap();
        let files_written = || fs::read_dir(&written).map(Iterator::count).unwrap_or(0);
        let whole = files_written();
        assert!(written.join("manifest.json").is_file() && whole > 1);
        // The user removes it now (`extensions.remove`).
        let removing = {
            let (db, root, id) = (db.clone(), root.clone(), id.clone());
            thread::spawn(move || {
                remove_with(&root, &id, {
                    let id = id.clone();
                    move || db.call(move |conn| forget(conn, &id))
                })
            })
        };
        // It waits: the files being written stay as they are.
        let until = Instant::now() + Duration::from_millis(300);
        while Instant::now() < until {
            assert!(
                !removing.is_finished(),
                "removed while a new version was being written"
            );
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(files_written(), whole);
        go_tx.send(()).unwrap();
        let installed = installing.join().unwrap().unwrap();
        assert_eq!(installed.version, "1.3.0");
        assert!(removing.join().unwrap().unwrap());
        // Installed, then removed: no row, and no files.
        assert!(db.call(|conn| list(conn)).unwrap().is_empty());
        assert!(!root.join(&id).exists());
        // And the other way round: an install asked for while a removal is
        // under way waits for it, and installs anew.
        let again = {
            let _removing = one_change_at_a_time();
            let (db, into) = (db.clone(), root.clone());
            let installing = thread::spawn(move || {
                install_with(
                    &into,
                    &package(MANIFEST),
                    "",
                    NewState::default(),
                    |staged| db.call(move |conn| Ok(record(conn, &staged)))?,
                )
            });
            thread::sleep(Duration::from_millis(100));
            assert!(!installing.is_finished());
            assert!(!root.join(&id).exists());
            installing
        };
        let installed = again.join().unwrap().unwrap();
        assert!(root
            .join(&id)
            .join(&installed.directory)
            .join("manifest.json")
            .is_file());
    }

    /// Removing on the database's thread waits for nothing (the self-test
    /// does): it leaves a version being written whole, so that its install
    /// never records one whose files are gone.
    #[test]
    fn a_removal_that_does_not_wait_leaves_a_version_being_written_whole() {
        let dir = tempfile::tempdir().unwrap();
        let root = root_of(dir.path());
        let mut conn = conn();
        let first = install(&mut conn, &root, &package(MANIFEST), "").unwrap();
        let staged = stage(
            &root,
            &package(&MANIFEST.replace("1.2.3", "1.3.0")),
            "",
            NewState::default(),
        )
        .unwrap();
        let written = root.join(&staged.id).join(&staged.directory);
        let whole = fs::read_dir(&written).unwrap().count();
        assert!(remove(&conn, &root, &first.id).unwrap());
        assert!(list(&conn).unwrap().is_empty());
        assert!(!root.join(&first.id).join(&first.directory).exists());
        assert_eq!(fs::read_dir(&written).unwrap().count(), whole);
        // Its install goes on: what is recorded has all its files.
        let recorded = record(&mut conn, &staged).unwrap();
        assert_eq!(recorded.replaced, None);
        assert_eq!(wanted(&conn, &root).unwrap().len(), 1);
        // Removed again, nothing is left.
        assert!(remove(&conn, &root, &first.id).unwrap());
        assert!(!root.join(&first.id).exists());
    }

    #[test]
    fn what_nothing_refers_to_is_collected_and_nothing_else() {
        let dir = tempfile::tempdir().unwrap();
        let root = root_of(dir.path());
        let mut conn = conn();
        let installed = install(&mut conn, &root, &package(MANIFEST), "").unwrap();
        // A replaced version that could not be removed at the time, an
        // extension whose row is gone, and things that are not this
        // module's.
        let stale_version = root.join(&installed.id).join("1.0.0-00000000");
        let stale_extension = root.join("a".repeat(32)).join("1.0-11111111");
        let foreign = root.join("not-an-extension");
        let odd = root.join(&installed.id).join("user's notes");
        for path in [&stale_version, &stale_extension, &foreign, &odd] {
            fs::create_dir_all(path).unwrap();
            fs::write(path.join("file.txt"), b"x").unwrap();
        }
        fs::write(root.join("readme.txt"), b"x").unwrap();
        assert_eq!(cleanup_fixture(&conn, &root).unwrap(), 2);
        assert!(!stale_version.exists());
        assert!(!root.join("a".repeat(32)).exists());
        assert!(foreign.is_dir() && odd.is_dir());
        assert!(root.join("readme.txt").is_file());
        assert!(root
            .join(&installed.id)
            .join(&installed.directory)
            .join("manifest.json")
            .is_file());
        assert_eq!(cleanup_fixture(&conn, &root).unwrap(), 0);
        // A root that is not there is nothing to collect.
        assert_eq!(cleanup_fixture(&conn, &dir.path().join("none")).unwrap(), 0);
    }

    #[test]
    fn deferred_cleanup_keeps_the_current_version_after_startup_migration() {
        let db = storage::Db::open_in_memory(&PROFILE_SCHEMA).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("extensions");
        let pkg = package(
            r#"{"manifest_version":3,"name":"E","version":"1.0","background":{"service_worker":"bg.js"}}"#,
        );
        let staged = stage(&root, &pkg, "local", NewState::default()).unwrap();
        let startup_root = root.clone();
        let installed = db
            .call(move |conn| {
                let installed = record(conn, &staged).unwrap().installed;
                equip_installed(conn, &startup_root)?;
                Ok(installed)
            })
            .unwrap();
        let stale = root.join(&installed.id).join("0.1-11111111");
        fs::create_dir_all(&stale).unwrap();
        assert_eq!(collect_garbage(&db, &root).unwrap(), 1);
        assert!(root
            .join(&installed.id)
            .join(&installed.directory)
            .join("manifest.json")
            .is_file());
        assert!(!stale.exists());
        assert!(root.join(WINDOWS_CHECKED).is_file());
    }

    #[test]
    fn what_an_engine_was_given_is_remembered_beside_it() {
        let dir = tempfile::tempdir().unwrap();
        assert!(read_synced(dir.path()).is_empty());
        let given: std::collections::HashMap<String, String> =
            [("a".repeat(32), "1.0-abcd".to_string())].into();
        write_synced(dir.path(), &given);
        assert_eq!(read_synced(dir.path()), given);
        assert!(!dir.path().join(format!("{SYNCED_FILE}.tmp")).exists());
        // Overwriting replaces the previous record atomically with no temp file left behind.
        let updated: std::collections::HashMap<String, String> =
            [("b".repeat(32), "2.0-ef01".to_string())].into();
        write_synced(dir.path(), &updated);
        assert_eq!(read_synced(dir.path()), updated);
        assert!(!dir.path().join(format!("{SYNCED_FILE}.tmp")).exists());
        // A file that makes no sense is nothing known.
        fs::write(dir.path().join(SYNCED_FILE), b"[1, 2").unwrap();
        assert!(read_synced(dir.path()).is_empty());
        assert!(read_synced(&dir.path().join("missing")).is_empty());
    }

    #[test]
    fn the_record_keeps_what_the_engine_would_not_let_go_of() {
        use crate::extensions::EngineReport;
        let map = |pairs: &[(&str, &str)]| -> std::collections::HashMap<String, String> {
            pairs
                .iter()
                .map(|(id, dir)| (id.to_string(), dir.to_string()))
                .collect()
        };
        let ids = |list: &[&str]| -> Vec<String> { list.iter().map(|id| id.to_string()).collect() };
        let refused = |id: &str| (id.to_string(), "Unspecified error (0x80004005)".to_string());

        // Taken: recorded with the directory it was given from.
        let given = map(&[("a", "1.0-new")]);
        let report = EngineReport {
            present: vec![("a".into(), true)],
            ..Default::default()
        };
        assert_eq!(synced_after(&map(&[]), &[], &given, &report), given);

        // Removed when it was no longer wanted: gone from the record.
        let report = EngineReport {
            listed: ids(&["a"]),
            removed: ids(&["a"]),
            ..Default::default()
        };
        assert!(synced_after(&map(&[("a", "1.0")]), &ids(&["a"]), &map(&[]), &report).is_empty());

        // The engine would not remove it: it is still the browser's to
        // remove, the next time.
        let report = EngineReport {
            listed: ids(&["a"]),
            refused: vec![refused("a")],
            ..Default::default()
        };
        assert_eq!(
            synced_after(&map(&[("a", "1.0")]), &ids(&["a"]), &map(&[]), &report),
            map(&[("a", "1.0")])
        );

        // A new version was refused: the old one is what the record says the
        // engine has, so the new one is tried again and an uninstall still
        // reaches it.
        assert_eq!(
            synced_after(
                &map(&[("a", "1.0")]),
                &ids(&["a"]),
                &map(&[("a", "2.0")]),
                &report
            ),
            map(&[("a", "1.0")])
        );

        // Written down before the engine is asked: a new one with no
        // directory (so it is given again until the engine has it), one
        // already known as it was.
        let ahead = synced_ahead(&map(&[("a", "1.0")]), ["a", "b"]);
        assert_eq!(ahead, map(&[("a", "1.0"), ("b", "")]));
        // Once the engine has it, the record says where from.
        let both = map(&[("a", "1.0"), ("b", "2.0")]);
        let report = EngineReport {
            listed: ids(&["a"]),
            present: vec![("a".into(), true), ("b".into(), true)],
            ..Default::default()
        };
        assert_eq!(synced_after(&ahead, &ids(&["a"]), &both, &report), both);
        // The engine would not take the new one: it stays written down, with
        // no directory, and is offered again.
        let report = EngineReport {
            listed: ids(&["a"]),
            present: vec![("a".into(), true)],
            refused: vec![refused("b")],
            ..Default::default()
        };
        assert_eq!(
            synced_after(&ahead, &ids(&["a"]), &both, &report),
            map(&[("a", "1.0"), ("b", "")])
        );

        // What another plan wrote meanwhile - ahead of a plan waiting behind
        // this one, or in a later answer - is not this plan's to undo.
        let report = EngineReport {
            listed: ids(&["a", "m"]),
            present: vec![("a".into(), true)],
            engines_own: ids(&["m"]),
            ..Default::default()
        };
        assert_eq!(
            synced_after(
                &map(&[("a", "1.0"), ("y", ""), ("z", "3.0")]),
                &ids(&["a"]),
                &map(&[("a", "1.0")]),
                &report
            ),
            map(&[("a", "1.0"), ("y", ""), ("z", "3.0")])
        );
        // One this plan knew of that the engine does not have any more goes.
        assert_eq!(
            synced_after(
                &map(&[("a", "1.0"), ("z", "3.0")]),
                &ids(&["a", "z"]),
                &map(&[("a", "1.0")]),
                &report
            ),
            map(&[("a", "1.0")])
        );

        // Something the engine refused that the browser never gave it, and
        // the engine's own extensions, never enter the record.
        let report = EngineReport {
            listed: ids(&["a", "mhjfbmdgcfjbbpaeojofohoefgiehjai"]),
            present: vec![("a".into(), true)],
            refused: vec![refused("b")],
            engines_own: ids(&["mhjfbmdgcfjbbpaeojofohoefgiehjai"]),
            ..Default::default()
        };
        assert_eq!(
            synced_after(&map(&[]), &[], &map(&[("a", "1.0")]), &report),
            map(&[("a", "1.0")])
        );
    }

    #[test]
    fn the_record_of_an_engine_not_started_yet_is_kept() {
        // The first plan of an engine is written down before the engine
        // has made its data directory.
        let dir = tempfile::tempdir().unwrap();
        let engine = dir.path().join("webview").join("proxy-1");
        let ahead: std::collections::HashMap<String, String> =
            [("a".repeat(32), String::new())].into();
        write_synced(&engine, &ahead);
        assert_eq!(read_synced(&engine), ahead);
    }

    #[test]
    fn an_extension_whose_files_are_gone_is_not_given_to_the_engine() {
        let dir = tempfile::tempdir().unwrap();
        let root = root_of(dir.path());
        let mut conn = conn();
        let installed = install(&mut conn, &root, &package(MANIFEST), "").unwrap();
        fs::remove_dir_all(root.join(&installed.id)).unwrap();
        assert!(wanted(&conn, &root).unwrap().is_empty());
        // It is still listed, so that the user can remove or reinstall it.
        assert_eq!(list(&conn).unwrap().len(), 1);
        // The engine was never even offered it, so it has nothing to
        // refuse - the gap files_missing_problems exists to close.
        let problems: Vec<(String, String)> =
            files_missing_problems(&list(&conn).unwrap(), &wanted(&conn, &root).unwrap()).collect();
        assert_eq!(problems, [(installed.id, "its files are missing".into())]);
    }

    fn bare_installed(id: &str, enabled: bool) -> Installed {
        Installed {
            id: id.into(),
            name: "Example".into(),
            version: "1.0".into(),
            description: String::new(),
            enabled,
            pinned: false,
            sites: None,
            directory: "1".into(),
            origin: "zip".into(),
            source: String::new(),
            verified: false,
            manifest_version: 3,
            assessment: serde_json::Value::Null,
            options_page: None,
            popup_page: None,
            icon: None,
            installed_at: 0,
            updated_at: 0,
        }
    }

    fn bare_wanted(id: &str) -> Wanted {
        Wanted {
            id: id.into(),
            directory: "1".into(),
            path: PathBuf::new(),
            enabled: true,
            options_page: None,
            popup_page: None,
            sites: None,
        }
    }

    #[test]
    fn files_missing_problems_is_silent_for_a_disabled_or_present_extension() {
        let installed = [
            bare_installed("present", true),
            bare_installed("disabled", false),
        ];
        let wanted_now = [bare_wanted("present")];
        assert_eq!(files_missing_problems(&installed, &wanted_now).count(), 0);
    }

    #[test]
    fn a_directory_name_still_differs_when_the_random_source_fails() {
        // Two names minted back to back, in the same millisecond, with a
        // random source that always fails - the one real circumstance a
        // discarded getrandom result collapses into pure duplicates,
        // since the timestamp component alone repeats for as long as the
        // millisecond lasts.
        let a = directory_name_with_random("1.2.3", |_| Err(getrandom::Error::UNSUPPORTED));
        let b = directory_name_with_random("1.2.3", |_| Err(getrandom::Error::UNSUPPORTED));
        assert_ne!(a, b);
        assert!(is_directory_name(&a), "{a:?}");
        assert!(is_directory_name(&b), "{b:?}");
    }
}

#[cfg(test)]
mod site_tests {
    use super::site_host;

    #[test]
    fn a_site_is_named_by_its_host() {
        assert_eq!(
            site_host("https://Mail.Example.com/inbox?x=1").as_deref(),
            Some("mail.example.com")
        );
        assert_eq!(
            site_host("example.com:8443").as_deref(),
            Some("example.com")
        );
        assert_eq!(site_host("*.example.com").as_deref(), Some("*.example.com"));
        assert_eq!(
            site_host("https://Example.COM./path").as_deref(),
            Some("example.com")
        );
        let long_label = format!("{}.example.com", "a".repeat(64));
        for bad in [
            "",
            "localhost",
            "exa mple.com",
            "*.",
            ".",
            "a..b",
            "javascript:alert(1)",
            "*://x/*",
            "-bad.example.com",
            "bad-.example.com",
            "a.-.b",
            long_label.as_str(),
        ] {
            assert_eq!(site_host(bad), None, "{bad}");
        }
    }

    #[test]
    fn read_synced_rejects_oversized_file_and_write_synced_leaves_no_tmp() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(super::SYNCED_FILE);
        let tmp = dir.path().join(format!("{}.tmp", super::SYNCED_FILE));
        let mut first = std::collections::HashMap::new();
        first.insert("a".repeat(32), "1.0".to_string());
        super::write_synced(dir.path(), &first);
        assert_eq!(super::read_synced(dir.path()), first);
        assert!(!tmp.exists());

        let mut second = std::collections::HashMap::new();
        second.insert("b".repeat(32), "2.0".to_string());
        super::write_synced(dir.path(), &second);
        assert_eq!(super::read_synced(dir.path()), second);
        assert!(!tmp.exists());

        // An oversized file is discarded without allocating its full contents.
        let file = std::fs::File::create(&path).unwrap();
        file.set_len(super::MAX_SYNCED_BYTES + 1).unwrap();
        drop(file);
        assert!(super::read_synced(dir.path()).is_empty());
    }

    #[test]
    fn copy_dir_copies_nested_files_and_refuses_excessive_depth() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src");
        let dst = dir.path().join("dst");
        let nested = src.join("sub");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::write(nested.join("bg.js"), b"console.log(1)").unwrap();

        super::copy_dir(&src, &dst).unwrap();
        assert_eq!(
            std::fs::read(dst.join("sub").join("bg.js")).unwrap(),
            b"console.log(1)"
        );

        let mut deep = dir.path().join("deep");
        for i in 0..=(super::MAX_COPY_DEPTH + 1) {
            deep = deep.join(format!("d{i}"));
        }
        std::fs::create_dir_all(&deep).unwrap();
        let err =
            super::copy_dir(&dir.path().join("deep"), &dir.path().join("deep-out")).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
    }

    #[test]
    fn matching_ids_filters_by_mode_folded_text_and_order() {
        let conn = crate::storage::open_memory_connection(&crate::storage::PROFILE_SCHEMA).unwrap();
        let insert = |id: &str, name: &str, desc: &str, enabled: i64, installed_at: i64| {
            conn.execute(
                "INSERT INTO extensions (id, name, version, description, enabled, directory,
                     origin, source, verified, manifest_version, assessment, installed_at,
                     updated_at, pinned, sites)
                 VALUES (?1, ?2, '1.0', ?3, ?4, 'd1', 'zip', '', 0, 3, '{\"risk\":\"low\"}',
                     ?5, ?5, 0, '[\"example.com\"]')",
                rusqlite::params![id, name, desc, enabled, installed_at],
            )
            .unwrap();
        };
        let a = "a".repeat(32);
        let b = "b".repeat(32);
        let c = "c".repeat(32);
        insert(&a, "Alpha Blocker", "Blocks trackers", 1, 10);
        insert(&b, "Beta Notes", "Save quick thoughts", 0, 30);
        insert(&c, "Gamma Proxy", "ALPHA routing helper", 1, 20);

        let all_alpha = super::matching_ids(&conn, "  alpha ", "", false, |_| false).unwrap();
        assert_eq!(all_alpha, vec![a.clone(), c.clone()]);
        assert_eq!(
            super::matching_ids(&conn, "", "enabled", true, |_| false).unwrap(),
            vec![c.clone(), a.clone()]
        );
        assert_eq!(
            super::matching_ids(&conn, "", "disabled", false, |_| false).unwrap(),
            vec![b.clone()]
        );
        assert_eq!(
            super::matching_ids(&conn, "", "problem", false, |id| id == b).unwrap(),
            vec![b.clone()]
        );
        assert_eq!(
            super::matching_ids(&conn, &c[..8], "", false, |_| false).unwrap(),
            vec![c.clone()]
        );

        #[cfg(shell)]
        {
            let expanded = std::collections::HashSet::from([a.clone()]);
            let cards = super::list_cards(&conn, &expanded).unwrap();
            assert_eq!(cards.len(), 3);
            let card_a = cards.iter().find(|e| e.id == a).unwrap();
            let card_b = cards.iter().find(|e| e.id == b).unwrap();
            assert_eq!(card_a.assessment["risk"], "low");
            assert_eq!(
                card_a.sites.as_deref(),
                Some(&["example.com".to_string()][..])
            );
            assert!(card_b.assessment.is_null());
            assert!(card_b.sites.is_none());
        }
    }
}
