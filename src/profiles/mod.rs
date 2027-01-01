//! User profiles.
//!
//! A profile is a directory (`profiles/<id>/`) with its own database and its
//! own WebView2 user data folders, plus a row in the global registry. Nothing
//! is shared between profiles: history, bookmarks, cookies, cache, settings
//! and proxy configuration are all physically separate. Each profile runs in
//! its own browser process (see `app::instance`).

use std::{fs, io, path::Path};

use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;

use crate::{
    app::paths::{is_valid_profile_id, AppPaths},
    storage::{self, now_ms},
};

pub const DEFAULT_PROFILE_ID: &str = "default";

/// The English name older versions gave the first profile. Nobody chose it,
/// and every interface language showed it as typed; see
/// [`forget_builtin_name`].
const BUILTIN_DEFAULT_NAME: &str = "Personal";

/// Set in the installation-wide settings once the built-in name has been
/// cleared, so that a name the user types later is never touched.
const BUILTIN_NAME_CLEARED: &str = "profiles.builtin_name_cleared";

/// Avatar colors offered in the UI.
pub const PROFILE_COLORS: &[&str] = &[
    "#7c5cff", "#3b82f6", "#06b6d4", "#10b981", "#f59e0b", "#f43f5e", "#a855f7", "#64748b",
];

#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct PaletteEntry {
    pub bg: &'static str,
    pub fg: &'static str,
}

/// Computes high-contrast foreground color (`#ffffff` or `#151515`) using
/// WCAG relative luminance, matching the UI helper.
pub fn contrast_color(hex: &str) -> &'static str {
    let digits = hex.trim().strip_prefix('#').unwrap_or(hex.trim());
    let (r, g, b) = match digits.len() {
        3 => {
            let mut it = digits.bytes();
            let expand = |c: u8| -> Option<u8> {
                let d = (c as char).to_digit(16)? as u8;
                Some(d * 17)
            };
            match (
                it.next().and_then(expand),
                it.next().and_then(expand),
                it.next().and_then(expand),
            ) {
                (Some(r), Some(g), Some(b)) => (r, g, b),
                _ => return "#ffffff",
            }
        }
        6 => match (
            u8::from_str_radix(&digits[0..2], 16).ok(),
            u8::from_str_radix(&digits[2..4], 16).ok(),
            u8::from_str_radix(&digits[4..6], 16).ok(),
        ) {
            (Some(r), Some(g), Some(b)) => (r, g, b),
            _ => return "#ffffff",
        },
        _ => return "#ffffff",
    };
    let linear = |v: u8| -> f64 {
        let s = f64::from(v) / 255.0;
        if s <= 0.03928 {
            s / 12.92
        } else {
            ((s + 0.055) / 1.055).powf(2.4)
        }
    };
    let lum = 0.2126 * linear(r) + 0.7152 * linear(g) + 0.0722 * linear(b);
    let white = 1.05 / (lum + 0.05);
    let dark = (lum + 0.05) / 0.0575;
    if white >= dark {
        "#ffffff"
    } else {
        "#151515"
    }
}

/// Static profile palette with precomputed accessible foreground colors.
pub fn palette() -> Vec<PaletteEntry> {
    PROFILE_COLORS
        .iter()
        .map(|&bg| PaletteEntry {
            bg,
            fg: contrast_color(bg),
        })
        .collect()
}

#[derive(Debug, thiserror::Error)]
pub enum ProfileError {
    #[error("profile not found")]
    NotFound,
    #[error("profile name must be 1-40 characters")]
    InvalidName,
    #[error("unknown profile color")]
    InvalidColor,
    #[error("the last remaining profile cannot be deleted")]
    LastProfile,
    #[error("the profile is in use; close its windows first")]
    InUse,
    #[error(transparent)]
    Storage(#[from] storage::Error),
    #[error(transparent)]
    Io(#[from] io::Error),
}

impl From<rusqlite::Error> for ProfileError {
    fn from(err: rusqlite::Error) -> Self {
        ProfileError::Storage(err.into())
    }
}

type Result<T> = std::result::Result<T, ProfileError>;

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Profile {
    pub id: String,
    /// The name the user gave the profile. Empty for one never named (the
    /// first profile, until the user renames it): the interface shows it
    /// under the default name of its own language ("Profile 1", as Edge).
    pub name: String,
    pub color: String,
    pub created_at: i64,
    pub last_used: i64,
    pub position: i64,
}

fn row_to_profile(row: &rusqlite::Row<'_>) -> rusqlite::Result<Profile> {
    Ok(Profile {
        id: row.get(0)?,
        name: row.get(1)?,
        color: row.get(2)?,
        created_at: row.get(3)?,
        last_used: row.get(4)?,
        position: row.get(5)?,
    })
}

const SELECT_ALL_SQL: &str =
    "SELECT id, name, color, created_at, last_used, position FROM profiles ORDER BY position, created_at";
const SELECT_ONE_SQL: &str =
    "SELECT id, name, color, created_at, last_used, position FROM profiles WHERE id = ?1";

pub(crate) fn clean_name(name: &str) -> Result<String> {
    let mut cleaned = String::with_capacity(name.len());
    for word in name.split_whitespace() {
        if !cleaned.is_empty() {
            cleaned.push(' ');
        }
        cleaned.push_str(word);
    }
    if cleaned.is_empty() || cleaned.chars().count() > 40 || cleaned.chars().any(char::is_control) {
        return Err(ProfileError::InvalidName);
    }
    Ok(cleaned)
}

pub fn list(conn: &Connection) -> Result<Vec<Profile>> {
    let mut stmt = conn.prepare_cached(SELECT_ALL_SQL)?;
    let rows = stmt.query_map([], row_to_profile)?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

pub fn get(conn: &Connection, id: &str) -> Result<Profile> {
    conn.prepare_cached(SELECT_ONE_SQL)?
        .query_row([id], row_to_profile)
        .optional()?
        .ok_or(ProfileError::NotFound)
}

/// Makes sure at least the default profile exists and returns all profiles.
///
/// The first profile is created without a name (see [`Profile::name`]): the
/// interface names it in its own language until the user names it.
pub fn ensure_default(conn: &Connection) -> Result<Vec<Profile>> {
    forget_builtin_name(conn)?;
    let existing = list(conn)?;
    if !existing.is_empty() {
        return Ok(existing);
    }
    // Concurrent first-time startups may both observe an empty table before
    // inserting; IGNORE keeps both idempotent instead of failing on UNIQUE.
    conn.execute(
        "INSERT OR IGNORE INTO profiles (id, name, color, created_at, last_used, position)
         VALUES (?1, '', ?2, ?3, 0, 0)",
        params![DEFAULT_PROFILE_ID, PROFILE_COLORS[0], now_ms()],
    )?;
    list(conn)
}

/// Clears the built-in English name of a first profile created by an older
/// version, once: such a profile is then shown like a new one, under the
/// default name of the interface's language. The installation-wide settings
/// remember that this was done, so a name the user types later - even this
/// one - is kept as typed.
///
/// Each statement is atomic and repeating them changes nothing, so two
/// browser processes starting at once cannot get in each other's way.
fn forget_builtin_name(conn: &Connection) -> Result<()> {
    conn.execute(
        "UPDATE profiles SET name = ''
         WHERE id = ?1 AND name = ?2
           AND NOT EXISTS (SELECT 1 FROM global_settings WHERE key = ?3)",
        params![
            DEFAULT_PROFILE_ID,
            BUILTIN_DEFAULT_NAME,
            BUILTIN_NAME_CLEARED
        ],
    )?;
    conn.execute(
        "INSERT OR IGNORE INTO global_settings (key, value) VALUES (?1, '1')",
        [BUILTIN_NAME_CLEARED],
    )?;
    Ok(())
}

fn slug(name: &str) -> String {
    let mut slug = String::with_capacity(name.len().min(20));
    for c in name.chars() {
        if c.is_ascii_alphanumeric() {
            slug.push(c.to_ascii_lowercase());
        } else if !slug.ends_with('-') && !slug.is_empty() {
            slug.push('-');
        }
        if slug.len() >= 20 {
            break;
        }
    }
    let slug = slug.trim_matches('-').to_string();
    if slug.is_empty() {
        "profile".to_string()
    } else {
        slug
    }
}

fn push_hex_lower(out: &mut String, bytes: &[u8]) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
}

fn push_random_suffix(out: &mut String) {
    let mut bytes = [0u8; 4];
    if getrandom::fill(&mut bytes).is_err() {
        bytes = (now_ms() as u32).to_le_bytes();
    }
    push_hex_lower(out, &bytes);
}

#[cfg(test)]
fn random_suffix() -> String {
    let mut out = String::with_capacity(8);
    push_random_suffix(&mut out);
    out
}

/// Creates a profile and returns it. The id is derived from the name plus a
/// random suffix so that ids are unique and never reused.
pub fn create(conn: &Connection, name: &str, color: &str) -> Result<Profile> {
    let name = clean_name(name)?;
    if !PROFILE_COLORS.contains(&color) {
        return Err(ProfileError::InvalidColor);
    }
    let max_position: i64 = conn
        .prepare_cached("SELECT COALESCE(MAX(position), -1) FROM profiles")?
        .query_row([], |r| r.get(0))?;
    let position = max_position.checked_add(1).ok_or_else(|| {
        ProfileError::Storage(storage::Error::Invalid("position overflow".into()))
    })?;
    let prefix = slug(&name);
    let mut insert = conn.prepare_cached(
        "INSERT OR IGNORE INTO profiles (id, name, color, created_at, last_used, position)
         VALUES (?1, ?2, ?3, ?4, 0, ?5)",
    )?;
    let mut id = String::with_capacity(prefix.len() + 1 + 8);
    for _ in 0..8 {
        id.clear();
        id.push_str(&prefix);
        id.push('-');
        push_random_suffix(&mut id);
        debug_assert!(is_valid_profile_id(&id));
        let inserted = insert.execute(params![id, name, color, now_ms(), position])?;
        if inserted == 1 {
            return get(conn, &id);
        }
    }
    Err(ProfileError::Storage(storage::Error::Invalid(
        "could not allocate a profile id".into(),
    )))
}

pub fn rename(conn: &Connection, id: &str, name: &str) -> Result<()> {
    let name = clean_name(name)?;
    match conn
        .prepare_cached("UPDATE profiles SET name = ?2 WHERE id = ?1")?
        .execute(params![id, name])?
    {
        0 => Err(ProfileError::NotFound),
        _ => Ok(()),
    }
}

pub fn set_color(conn: &Connection, id: &str, color: &str) -> Result<()> {
    if !PROFILE_COLORS.contains(&color) {
        return Err(ProfileError::InvalidColor);
    }
    match conn
        .prepare_cached("UPDATE profiles SET color = ?2 WHERE id = ?1")?
        .execute(params![id, color])?
    {
        0 => Err(ProfileError::NotFound),
        _ => Ok(()),
    }
}

/// Records that a profile was just used.
pub fn touch(conn: &Connection, id: &str) -> Result<()> {
    conn.prepare_cached("UPDATE profiles SET last_used = ?2 WHERE id = ?1")?
        .execute(params![id, now_ms()])?;
    Ok(())
}

/// The profile to start with: the most recently used one.
pub fn last_used(conn: &Connection) -> Result<Profile> {
    let profiles = ensure_default(conn)?;
    profiles
        .into_iter()
        .max_by_key(|p| (p.last_used, std::cmp::Reverse(p.position)))
        .ok_or(ProfileError::NotFound)
}

/// Deletes a profile: its registry row and its whole data directory.
///
/// Refused while the profile is running and for the last remaining profile.
/// The caller is responsible for having asked the user to confirm.
pub fn delete(conn: &Connection, paths: &AppPaths, id: &str) -> Result<()> {
    // A nested SAVEPOINT cannot commit the caller's transaction. Removing
    // the directory after RELEASE would lose the data on an outer rollback.
    if !conn.is_autocommit() {
        return Err(
            storage::Error::Invalid("profile deletion needs its own transaction".into()).into(),
        );
    }
    let tx = rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate)?;
    let profile = get(&tx, id)?;
    let profile_paths = paths.profile(&profile.id).ok_or(ProfileError::NotFound)?;
    let profiles_dir = paths.profiles_dir();
    let another: bool = tx
        .prepare_cached("SELECT EXISTS(SELECT 1 FROM profiles WHERE id <> ?1)")?
        .query_row([id], |row| row.get(0))?;
    if !another {
        return Err(ProfileError::LastProfile);
    }
    let mut moved_to: Option<std::path::PathBuf> = None;
    let mut unlink = false;
    let outcome = (|| -> Result<()> {
        let dir = profile_paths.dir();
        if dir.parent() != Some(profiles_dir.as_path()) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "profile directory is outside the profiles folder",
            )
            .into());
        }
        match fs::symlink_metadata(dir) {
            Ok(meta) if meta.file_type().is_symlink() => {
                // Never follow or rename a symlink target: unlink directly
                // after the DB row delete succeeds below.
                unlink = true;
            }
            Ok(meta) if !meta.is_dir() => {
                return Err(io::Error::from(io::ErrorKind::InvalidInput).into());
            }
            Ok(_) => {
                if crate::app::instance::is_running(&profile_paths) {
                    return Err(ProfileError::InUse);
                }
                // Atomically move the directory aside before removing the DB
                // row: on Windows this fails immediately if any process still
                // holds a file open inside the profile, closing the TOCTOU
                // window between `is_running()` and `remove_dir_all()`.
                let mut trash_name = String::with_capacity(11 + profile.id.len() + 20);
                trash_name.push_str(".deleting-");
                trash_name.push_str(&profile.id);
                trash_name.push('-');
                {
                    use std::fmt::Write as _;
                    let _ = write!(trash_name, "{}-", std::process::id());
                }
                push_random_suffix(&mut trash_name);
                let trash = profiles_dir.join(trash_name);
                match fs::rename(dir, &trash) {
                    Ok(()) => moved_to = Some(trash),
                    Err(err) if is_dir_busy(&err) => return Err(ProfileError::InUse),
                    Err(err) => return Err(err.into()),
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(err.into()),
        }
        let removed = tx
            .prepare_cached("DELETE FROM profiles WHERE id = ?1")?
            .execute([id])?;
        if removed != 1 {
            return Err(ProfileError::NotFound);
        }
        tx.commit()?;
        Ok(())
    })();

    if let Err(error) = outcome {
        if let Some(trash) = moved_to {
            if let Err(err) = fs::rename(&trash, profile_paths.dir()) {
                tracing::error!(dir = %trash.display(), %err, "could not restore profile after failed deletion");
                return Err(err.into());
            }
        }
        return Err(error);
    }

    if let Some(trash) = moved_to {
        if let Err(err) = remove_profile_dir(&profiles_dir, &trash) {
            tracing::warn!(dir = %trash.display(), %err, "deleted profile folder could not be fully removed");
        }
    } else if unlink {
        // Never recursively delete a replacement directory at the old name.
        let path = profile_paths.dir();
        if matches!(fs::symlink_metadata(path), Ok(m) if m.file_type().is_symlink()) {
            if let Err(err) = fs::remove_file(path).or_else(|_| fs::remove_dir(path)) {
                tracing::warn!(dir = %path.display(), %err, "deleted profile symlink could not be removed");
            }
        }
    }
    Ok(())
}

fn is_dir_busy(err: &io::Error) -> bool {
    err.kind() == io::ErrorKind::PermissionDenied
        || (cfg!(windows) && matches!(err.raw_os_error(), Some(5 | 32 | 33)))
}

/// Removes a profile directory, refusing anything that is not a direct,
/// non-symlink child of the profiles directory.
fn remove_profile_dir(profiles_dir: &Path, dir: &Path) -> io::Result<()> {
    if dir.parent() != Some(profiles_dir) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "profile directory is outside the profiles folder",
        ));
    }
    match fs::symlink_metadata(dir) {
        Ok(meta) if meta.file_type().is_symlink() => {
            // Never follow a link: remove the link itself, not its target.
            fs::remove_file(dir).or_else(|_| fs::remove_dir(dir))
        }
        Ok(_) => fs::remove_dir_all(dir),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::{open_memory_connection, GLOBAL_SCHEMA};

    fn conn() -> Connection {
        open_memory_connection(&GLOBAL_SCHEMA).unwrap()
    }

    #[test]
    fn default_profile_is_created_once() {
        let conn = conn();
        let profiles = ensure_default(&conn).unwrap();
        assert_eq!(profiles.len(), 1);
        assert_eq!(profiles[0].id, DEFAULT_PROFILE_ID);
        assert_eq!(ensure_default(&conn).unwrap().len(), 1);
    }

    /// The interface names an unnamed profile in its own language; the user
    /// names it like any other, and cannot take its name away again.
    #[test]
    fn the_first_profile_starts_without_a_name() {
        let conn = conn();
        assert_eq!(ensure_default(&conn).unwrap()[0].name, "");
        assert!(matches!(
            rename(&conn, DEFAULT_PROFILE_ID, "   "),
            Err(ProfileError::InvalidName)
        ));
        rename(&conn, DEFAULT_PROFILE_ID, "Дом").unwrap();
        assert_eq!(get(&conn, DEFAULT_PROFILE_ID).unwrap().name, "Дом");
        assert_eq!(ensure_default(&conn).unwrap()[0].name, "Дом");
    }

    /// An installation made by an older version has its first profile
    /// called "Personal", a name nobody chose: it is cleared once. The same
    /// name typed by the user, then or later, is kept.
    #[test]
    fn the_old_builtin_name_is_cleared_once() {
        let conn = conn();
        conn.execute(
            "INSERT INTO profiles (id, name, color, created_at) VALUES (?1, 'Personal', ?2, 1)",
            params![DEFAULT_PROFILE_ID, PROFILE_COLORS[0]],
        )
        .unwrap();
        let other = create(&conn, "Personal", PROFILE_COLORS[1]).unwrap();
        let profiles = ensure_default(&conn).unwrap();
        assert_eq!(profiles.len(), 2);
        assert_eq!(get(&conn, DEFAULT_PROFILE_ID).unwrap().name, "");
        assert_eq!(get(&conn, &other.id).unwrap().name, "Personal");

        rename(&conn, DEFAULT_PROFILE_ID, "Personal").unwrap();
        ensure_default(&conn).unwrap();
        last_used(&conn).unwrap();
        assert_eq!(get(&conn, DEFAULT_PROFILE_ID).unwrap().name, "Personal");
    }

    #[test]
    fn create_rename_recolor() {
        let conn = conn();
        ensure_default(&conn).unwrap();
        let work = create(&conn, "  Work   Stuff ", PROFILE_COLORS[1]).unwrap();
        assert_eq!(work.name, "Work Stuff");
        assert!(work.id.starts_with("work-stuff-"));
        assert!(is_valid_profile_id(&work.id));
        let cyr = create(&conn, "Работа", PROFILE_COLORS[2]).unwrap();
        assert!(
            cyr.id.starts_with("profile-"),
            "non-ASCII names get a generic slug"
        );
        assert_ne!(
            create(&conn, "Work Stuff", PROFILE_COLORS[1]).unwrap().id,
            work.id
        );

        rename(&conn, &work.id, "Job").unwrap();
        set_color(&conn, &work.id, PROFILE_COLORS[3]).unwrap();
        let updated = get(&conn, &work.id).unwrap();
        assert_eq!(
            (updated.name.as_str(), updated.color.as_str()),
            ("Job", PROFILE_COLORS[3])
        );
        assert_eq!(list(&conn).unwrap().len(), 4);
    }

    #[test]
    fn validation() {
        let conn = conn();
        assert!(matches!(
            create(&conn, "   ", PROFILE_COLORS[0]),
            Err(ProfileError::InvalidName)
        ));
        assert!(matches!(
            create(&conn, &"x".repeat(41), PROFILE_COLORS[0]),
            Err(ProfileError::InvalidName)
        ));
        assert!(matches!(
            create(&conn, "ok", "red"),
            Err(ProfileError::InvalidColor)
        ));
        assert!(matches!(
            create(&conn, "ok", "javascript:alert(1)"),
            Err(ProfileError::InvalidColor)
        ));
        assert!(matches!(
            rename(&conn, "missing", "x"),
            Err(ProfileError::NotFound)
        ));
        // The same clean_name() the in-memory name in handlers/system.rs
        // uses before persisting a rename - so a name this rejects can
        // never be accepted by one and refused by the other.
        assert!(matches!(
            rename(&conn, "missing", "bad\u{7}name"),
            Err(ProfileError::InvalidName)
        ));
    }

    #[test]
    fn clean_name_rejects_control_characters_but_keeps_other_text_as_is() {
        assert!(matches!(
            clean_name("bad\u{7}name"),
            Err(ProfileError::InvalidName)
        ));
        assert!(matches!(clean_name(""), Err(ProfileError::InvalidName)));
        assert_eq!(clean_name("  Work   Stuff  ").unwrap(), "Work Stuff");
    }

    #[test]
    fn last_used_selection() {
        let conn = conn();
        ensure_default(&conn).unwrap();
        let work = create(&conn, "Work", PROFILE_COLORS[1]).unwrap();
        assert_eq!(last_used(&conn).unwrap().id, DEFAULT_PROFILE_ID);
        touch(&conn, &work.id).unwrap();
        assert_eq!(last_used(&conn).unwrap().id, work.id);
    }

    #[test]
    fn delete_removes_data_and_respects_guards() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::at(dir.path());
        let conn = conn();
        ensure_default(&conn).unwrap();
        assert!(matches!(
            delete(&conn, &paths, DEFAULT_PROFILE_ID),
            Err(ProfileError::LastProfile)
        ));

        let work = create(&conn, "Work", PROFILE_COLORS[1]).unwrap();
        let work_paths = paths.profile(&work.id).unwrap();
        fs::create_dir_all(work_paths.webview_dir("default")).unwrap();
        fs::write(work_paths.db(), b"data").unwrap();

        // A running profile cannot be deleted.
        let guard = crate::app::instance::acquire(&work_paths, |_| {}).unwrap();
        assert!(matches!(
            delete(&conn, &paths, &work.id),
            Err(ProfileError::InUse)
        ));
        drop(guard);

        delete(&conn, &paths, &work.id).unwrap();
        assert!(!work_paths.dir().exists());
        assert!(matches!(get(&conn, &work.id), Err(ProfileError::NotFound)));
        assert!(matches!(
            delete(&conn, &paths, "missing"),
            Err(ProfileError::NotFound)
        ));
    }

    #[test]
    fn remove_profile_dir_refuses_foreign_paths() {
        let dir = tempfile::tempdir().unwrap();
        let profiles = dir.path().join("profiles");
        let outside = dir.path().join("precious");
        fs::create_dir_all(&profiles).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("file"), b"keep me").unwrap();
        assert!(remove_profile_dir(&profiles, &outside).is_err());
        assert!(remove_profile_dir(&profiles, &profiles.join("a").join("b")).is_err());
        assert!(outside.join("file").exists());
        // Missing directories are fine.
        remove_profile_dir(&profiles, &profiles.join("gone")).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_profile_dir_is_unlinked_not_followed() {
        let dir = tempfile::tempdir().unwrap();
        let profiles = dir.path().join("profiles");
        let target = dir.path().join("target");
        fs::create_dir_all(&profiles).unwrap();
        fs::create_dir_all(&target).unwrap();
        fs::write(target.join("file"), b"keep me").unwrap();
        let link = profiles.join("linked");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        remove_profile_dir(&profiles, &link).unwrap();
        assert!(!link.exists());
        assert!(target.join("file").exists(), "the link target must survive");
    }

    #[test]
    fn outer_rollback_cannot_resurrect_a_profile_without_its_files() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::at(dir.path());
        let conn = conn();
        ensure_default(&conn).unwrap();
        let work = create(&conn, "Work", PROFILE_COLORS[1]).unwrap();
        let profile = paths.profile(&work.id).unwrap();
        fs::create_dir_all(profile.dir()).unwrap();
        fs::write(profile.db(), b"keep").unwrap();
        conn.execute_batch("BEGIN").unwrap();
        assert!(delete(&conn, &paths, &work.id).is_err());
        conn.execute_batch("ROLLBACK").unwrap();
        assert_eq!(fs::read(profile.db()).unwrap(), b"keep");
        assert!(get(&conn, &work.id).is_ok());
    }

    #[test]
    fn delete_keeps_registry_and_dir_consistent_on_db_failure() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::at(dir.path());
        let conn = conn();
        ensure_default(&conn).unwrap();
        let work = create(&conn, "Work", PROFILE_COLORS[1]).unwrap();
        let work_paths = paths.profile(&work.id).unwrap();
        fs::create_dir_all(work_paths.dir()).unwrap();
        fs::write(work_paths.db(), b"data").unwrap();

        conn.execute_batch(
            "CREATE TEMP TRIGGER fail_profile_delete BEFORE DELETE ON profiles
             BEGIN SELECT RAISE(ABORT, 'simulated failure'); END;",
        )
        .unwrap();
        assert!(delete(&conn, &paths, &work.id).is_err());
        assert!(work_paths.dir().is_dir());
        assert!(work_paths.db().is_file());
        assert!(get(&conn, &work.id).is_ok());
        let leftovers: Vec<_> = fs::read_dir(paths.profiles_dir())
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with(".deleting-"))
            .collect();
        assert!(leftovers.is_empty());
    }

    #[test]
    fn delete_succeeds_even_with_leftover_same_pid_deleting_dir() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::at(dir.path());
        let conn = conn();
        ensure_default(&conn).unwrap();
        let work = create(&conn, "Work", PROFILE_COLORS[1]).unwrap();
        let work_paths = paths.profile(&work.id).unwrap();
        fs::create_dir_all(work_paths.dir()).unwrap();
        fs::write(work_paths.db(), b"data").unwrap();
        // Simulate a stale trash folder left by a previous interrupted delete.
        let stale =
            paths
                .profiles_dir()
                .join(format!(".deleting-{}-{}", work.id, std::process::id()));
        fs::create_dir_all(&stale).unwrap();

        delete(&conn, &paths, &work.id).unwrap();
        assert!(!work_paths.dir().exists());
        assert!(matches!(get(&conn, &work.id), Err(ProfileError::NotFound)));
    }

    #[test]
    fn palette_precomputes_contrast_colors() {
        let p = palette();
        assert_eq!(p.len(), PROFILE_COLORS.len());
        assert_eq!(contrast_color("#64748b"), "#ffffff");
        assert_eq!(contrast_color("#f59e0b"), "#151515");
        assert_eq!(contrast_color("#06b6d4"), "#151515");
        assert_eq!(contrast_color("not-a-color"), "#ffffff");
    }

    #[test]
    fn hundred_twenty_profiles_create_list_rename_last_used_and_delete() {
        let dir = tempfile::tempdir().unwrap();
        let paths = AppPaths::at(dir.path());
        let conn = conn();
        ensure_default(&conn).unwrap();
        let mut ids = std::collections::HashSet::with_capacity(121);
        ids.insert(DEFAULT_PROFILE_ID.to_string());
        let mut created = Vec::with_capacity(120);
        for i in 0..120 {
            let name = if i % 2 == 0 {
                format!("  Work   {i:03}  ")
            } else {
                format!("Профиль {i:03}")
            };
            let color = PROFILE_COLORS[i % PROFILE_COLORS.len()];
            let p = create(&conn, &name, color).unwrap();
            assert!(is_valid_profile_id(&p.id));
            assert!(ids.insert(p.id.clone()), "duplicate id {}", p.id);
            assert_eq!(p.position, (i + 1) as i64);
            created.push(p.id);
        }
        assert_eq!(list(&conn).unwrap().len(), 121);

        rename(&conn, &created[50], "  Renamed   50 ").unwrap();
        set_color(&conn, &created[50], PROFILE_COLORS[4]).unwrap();
        let updated = get(&conn, &created[50]).unwrap();
        assert_eq!(updated.name, "Renamed 50");
        assert_eq!(updated.color, PROFILE_COLORS[4]);

        touch(&conn, &created[119]).unwrap();
        assert_eq!(last_used(&conn).unwrap().id, created[119]);

        for id in &created {
            delete(&conn, &paths, id).unwrap();
        }
        assert_eq!(list(&conn).unwrap().len(), 1);
        assert!(matches!(
            delete(&conn, &paths, DEFAULT_PROFILE_ID),
            Err(ProfileError::LastProfile)
        ));
    }

    #[test]
    fn create_rejects_position_overflow_and_suffix_is_lowercase_hex() {
        let suffix = random_suffix();
        assert_eq!(suffix.len(), 8);
        assert!(suffix
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)));

        let conn = conn();
        conn.execute(
            "INSERT INTO profiles (id, name, color, created_at, last_used, position)
             VALUES ('edge', 'Edge', '#7c5cff', 1, 0, ?1)",
            [i64::MAX],
        )
        .unwrap();
        assert!(matches!(
            create(&conn, "Next", PROFILE_COLORS[0]),
            Err(ProfileError::Storage(_))
        ));
    }
}
