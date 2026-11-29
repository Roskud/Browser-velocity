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

use super::{id::is_valid_id, package::Package, permissions::Blocker};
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
    manifest_version, assessment, options_page, popup_page, icon, installed_at, updated_at, pinned";

fn row_to_installed(row: &rusqlite::Row<'_>) -> rusqlite::Result<Installed> {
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
        assessment: serde_json::from_str(&row.get::<_, String>(10)?)
            .unwrap_or(serde_json::Value::Null),
        options_page: row.get(11)?,
        popup_page: row.get(12)?,
        icon: row.get(13)?,
        installed_at: row.get(14)?,
        updated_at: row.get(15)?,
        pinned: row.get::<_, i64>(16)? != 0,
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

pub fn get(conn: &Connection, id: &str) -> storage::Result<Option<Installed>> {
    Ok(conn
        .prepare_cached(&format!("SELECT {COLUMNS} FROM extensions WHERE id = ?1"))?
        .query_row([id], row_to_installed)
        .optional()?)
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
    Ok(wanted_of(list(conn)?, root))
}

/// The installed extensions as listed, with those the engine should have
/// (see [`wanted`]) - from one reading of the table. An extension whose files
/// are gone stays listed, to be removed or installed again.
pub fn installed_and_wanted(
    conn: &Connection,
    root: &Path,
) -> storage::Result<(Vec<Installed>, Vec<Wanted>)> {
    let installed = list(conn)?;
    let wanted = wanted_of(installed.clone(), root);
    Ok((installed, wanted))
}

fn wanted_of(installed: Vec<Installed>, root: &Path) -> Vec<Wanted> {
    installed
        .into_iter()
        .filter(|extension| is_valid_id(&extension.id) && is_directory_name(&extension.directory))
        .map(|extension| Wanted {
            path: root.join(&extension.id).join(&extension.directory),
            options_page: extension.options_page,
            popup_page: extension.popup_page,
            id: extension.id,
            directory: extension.directory,
            enabled: extension.enabled,
        })
        .filter(|wanted| wanted.path.join("manifest.json").is_file())
        .collect()
}

/// Names this module gives the directory of an installed version.
fn is_directory_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
        && !name.starts_with('.')
}

fn new_directory_name(version: &str) -> String {
    let mut random = [0u8; 4];
    let _ = getrandom::fill(&mut random);
    let random: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
    let version: String = version
        .chars()
        .filter(|c| c.is_ascii_digit() || *c == '.')
        .take(24)
        .collect();
    format!("{version}-{random}{:x}", now_ms() & 0xFFFF)
}

/// Installs a package: writes its files and records it. An extension of the
/// same identifier is replaced, and stays enabled or disabled as it was.
///
/// `source` says where the package was fetched from, if it was.
pub fn install(
    conn: &mut Connection,
    root: &Path,
    package: &Package,
    source: &str,
) -> Result<Installed, StoreError> {
    if !package.assessment.blockers.is_empty() {
        return Err(StoreError::Blocked(package.assessment.blockers.clone()));
    }
    debug_assert!(is_valid_id(&package.id));
    let directory = new_directory_name(&package.manifest.version);
    let target = root.join(&package.id).join(&directory);
    package
        .write_to(&target)
        .map_err(|err| StoreError::Io(err.kind()))?;
    let icon = package.icon.as_ref().map(|(kind, image)| {
        format!(
            "data:{kind};base64,{}",
            base64::engine::general_purpose::STANDARD.encode(image)
        )
    });
    let assessment = serde_json::to_string(&package.assessment).unwrap_or_else(|_| "null".into());
    let now = now_ms();
    let recorded = (|| -> Result<Option<String>, StoreError> {
        let tx = conn.transaction()?;
        let previous: Option<(String, bool)> = tx
            .query_row(
                "SELECT directory, verified FROM extensions WHERE id = ?1",
                [&package.id],
                |row| Ok((row.get(0)?, row.get::<_, i64>(1)? != 0)),
            )
            .optional()?;
        // Identifiers of signed and unsigned packages never meet (see
        // `Package::assemble`). Should they ever: a package does not take
        // the place - and with it the stored data - of an extension whose
        // identity was established in another way.
        if previous
            .as_ref()
            .is_some_and(|(_, verified)| *verified != package.verified)
        {
            return Err(StoreError::AnotherIdentity);
        }
        let previous = previous.map(|(directory, _)| directory);
        tx.execute(
            "INSERT INTO extensions (id, name, version, description, enabled, directory, origin,
                 source, verified, manifest_version, assessment, options_page, popup_page, icon,
                 installed_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, 1, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?14)
             ON CONFLICT (id) DO UPDATE SET
                 name = excluded.name, version = excluded.version,
                 description = excluded.description, directory = excluded.directory,
                 origin = excluded.origin, source = excluded.source,
                 verified = excluded.verified, manifest_version = excluded.manifest_version,
                 assessment = excluded.assessment, options_page = excluded.options_page,
                 popup_page = excluded.popup_page, icon = excluded.icon,
                 updated_at = excluded.updated_at",
            params![
                package.id,
                package.name,
                package.manifest.version,
                package.description,
                directory,
                package.origin.as_str(),
                source,
                package.verified as i64,
                i64::from(package.manifest.manifest_version),
                assessment,
                package.manifest.options_page,
                package.manifest.popup_page,
                icon,
                now
            ],
        )?;
        tx.commit()?;
        Ok(previous)
    })();
    let previous = match recorded {
        Ok(previous) => previous,
        Err(err) => {
            let _ = fs::remove_dir_all(&target);
            return Err(err);
        }
    };
    // The version it replaces. If the engine still holds files of it open,
    // this fails now and the directory goes at the next start.
    if let Some(previous) = previous.filter(|previous| is_directory_name(previous)) {
        let _ = fs::remove_dir_all(root.join(&package.id).join(previous));
    }
    get(conn, &package.id)?
        .ok_or_else(|| StoreError::Storage(storage::Error::Invalid("the extension is gone".into())))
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

/// Removes an extension: its row and its files. False if there was none.
pub fn remove(conn: &Connection, root: &Path, id: &str) -> storage::Result<bool> {
    let removed = conn.execute("DELETE FROM extensions WHERE id = ?1", [id])? > 0;
    if removed && is_valid_id(id) {
        // If the engine holds files open, they go at the next start.
        let _ = fs::remove_dir_all(root.join(id));
    }
    Ok(removed)
}

/// The file in the data directory of a web engine that says which version
/// of each extension that engine was last given.
const SYNCED_FILE: &str = "velocity-extensions.json";

/// Which directory of each extension the engine with the data directory
/// `engine_dir` was last given, by identifier. Empty if nothing is known.
pub fn read_synced(engine_dir: &Path) -> std::collections::HashMap<String, String> {
    fs::read(engine_dir.join(SYNCED_FILE))
        .ok()
        .filter(|bytes| bytes.len() <= 1024 * 1024)
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

/// Records what an engine has been given. The engine's data directory is
/// made if it is not there yet: the first plan of an engine is written down
/// before the engine has started and made it.
pub fn write_synced(engine_dir: &Path, synced: &std::collections::HashMap<String, String>) {
    if let Ok(text) = serde_json::to_vec(synced) {
        let _ = fs::create_dir_all(engine_dir);
        let _ = fs::write(engine_dir.join(SYNCED_FILE), text);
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
    let still_there = |id: &str| {
        report.listed.iter().any(|listed| listed == id)
            || report.present.iter().any(|(present, _)| present == id)
            || report.refused.iter().any(|(refused, _)| refused == id)
    };
    for id in known.iter().chain(given.keys()) {
        if !still_there(id) {
            synced.remove(id);
        }
    }
    synced
}

/// Removes directories under `root` that no installed extension refers to:
/// replaced versions and removed extensions whose files were in use. Only
/// directories of the two shapes this module creates are touched. Returns
/// how many were removed.
pub fn collect_garbage(conn: &Connection, root: &Path) -> storage::Result<usize> {
    let installed = list(conn)?;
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
        match installed.iter().find(|extension| extension.id == id) {
            None => {
                if fs::remove_dir_all(&path).is_ok() {
                    removed += 1;
                }
            }
            Some(extension) => {
                for (directory, path) in children(&path) {
                    if directory != extension.directory
                        && is_directory_name(&directory)
                        && fs::remove_dir_all(&path).is_ok()
                    {
                        removed += 1;
                    }
                }
            }
        }
    }
    Ok(removed)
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
        assert_eq!(collect_garbage(&conn, &root).unwrap(), 2);
        assert!(!stale_version.exists());
        assert!(!root.join("a".repeat(32)).exists());
        assert!(foreign.is_dir() && odd.is_dir());
        assert!(root.join("readme.txt").is_file());
        assert!(root
            .join(&installed.id)
            .join(&installed.directory)
            .join("manifest.json")
            .is_file());
        assert_eq!(collect_garbage(&conn, &root).unwrap(), 0);
        // A root that is not there is nothing to collect.
        assert_eq!(collect_garbage(&conn, &dir.path().join("none")).unwrap(), 0);
    }

    #[test]
    fn what_an_engine_was_given_is_remembered_beside_it() {
        let dir = tempfile::tempdir().unwrap();
        assert!(read_synced(dir.path()).is_empty());
        let given: std::collections::HashMap<String, String> =
            [("a".repeat(32), "1.0-abcd".to_string())].into();
        write_synced(dir.path(), &given);
        assert_eq!(read_synced(dir.path()), given);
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
    }
}
