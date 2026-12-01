//! The saved passwords table: what the Settings page lists, reveals and
//! deletes. Only [`reveal`] hands a password out, and only as a [`Secret`].

use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;

use super::{Error, Result};
use crate::{
    security::{Secret, SecretVault, VaultError},
    storage::now_ms,
};

/// A saved password as the list shows it. The password itself is not in it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SavedPassword {
    pub id: i64,
    pub site: String,
    pub username: String,
    pub created_ms: i64,
}

/// Every saved password, by site and user name.
pub fn list(conn: &Connection) -> Result<Vec<SavedPassword>> {
    let mut stmt = conn.prepare_cached(
        "SELECT id, site, username, created_ms FROM saved_passwords
         ORDER BY site, username COLLATE NOCASE, id",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok(SavedPassword {
            id: row.get(0)?,
            site: row.get(1)?,
            username: row.get(2)?,
            created_ms: row.get(3)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

/// The password of one entry, as the vault gives it back. The caller shows
/// or copies it and lets it go; nothing here keeps or logs it.
pub fn reveal(conn: &Connection, vault: &dyn SecretVault, id: i64) -> Result<Secret> {
    let blob: Vec<u8> = conn
        .prepare_cached("SELECT secret FROM saved_passwords WHERE id = ?1")?
        .query_row([id], |row| row.get(0))
        .optional()?
        .ok_or(Error::NotFound)?;
    vault.unprotect(&blob).map_err(read_error)
}

/// Stores a password, unless the site and user name already have one that the
/// vault can read: that one is kept as it is. One it cannot read (saved by
/// another run of a session-only vault, or damaged) is replaced by this
/// password. Returns whether this call stored it.
pub fn add_if_new(
    conn: &Connection,
    vault: &dyn SecretVault,
    site: &str,
    username: &str,
    password: &Secret,
) -> Result<bool> {
    let stored: Option<Vec<u8>> = conn
        .prepare_cached("SELECT secret FROM saved_passwords WHERE site = ?1 AND username = ?2")?
        .query_row(params![site, username], |row| row.get(0))
        .optional()?;
    if let Some(blob) = &stored {
        // The copy the vault gives back is wiped as soon as it is dropped here.
        match vault.unprotect(blob) {
            Ok(_) => return Ok(false),
            // A refusal by the operating system may pass; the saved password
            // is left as it is rather than replaced by a guess.
            Err(err @ VaultError::Os(_)) => return Err(read_error(err)),
            Err(_) => {}
        }
    }
    let secret = vault.protect(password).map_err(write_error)?;
    if stored.is_some() {
        conn.prepare_cached(
            "UPDATE saved_passwords SET secret = ?3, created_ms = ?4
             WHERE site = ?1 AND username = ?2",
        )?
        .execute(params![site, username, secret, now_ms()])?;
    } else {
        conn.prepare_cached(
            "INSERT INTO saved_passwords (site, username, secret, created_ms)
             VALUES (?1, ?2, ?3, ?4)",
        )?
        .execute(params![site, username, secret, now_ms()])?;
    }
    Ok(true)
}

/// Deletes one entry, and has the vault forget its password first. Returns
/// false if there was no such entry.
pub fn delete(conn: &Connection, vault: &dyn SecretVault, id: i64) -> Result<bool> {
    let blob: Option<Vec<u8>> = conn
        .prepare_cached("SELECT secret FROM saved_passwords WHERE id = ?1")?
        .query_row([id], |row| row.get(0))
        .optional()?;
    let Some(blob) = blob else {
        return Ok(false);
    };
    vault.forget(&blob);
    let removed = conn
        .prepare_cached("DELETE FROM saved_passwords WHERE id = ?1")?
        .execute([id])?;
    Ok(removed > 0)
}

/// Deletes every entry, and has the vault forget their passwords first;
/// returns how many there were.
pub fn delete_all(conn: &Connection, vault: &dyn SecretVault) -> Result<usize> {
    let blobs: Vec<Vec<u8>> = conn
        .prepare_cached("SELECT secret FROM saved_passwords ORDER BY id")?
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    for blob in &blobs {
        vault.forget(blob);
    }
    Ok(conn.execute("DELETE FROM saved_passwords", [])?)
}

/// The vault could not give a password back: it was saved by another run of
/// a session-only vault, on another device or for another user, or it is
/// damaged, or the operating system refused. The page words them all alike.
fn read_error(_err: VaultError) -> Error {
    Error::Unreadable
}

fn write_error(err: VaultError) -> Error {
    Error::Protect(err.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::security::vault::MemoryVault;
    use crate::storage::{open_memory_connection, PROFILE_SCHEMA};
    use std::sync::Mutex;

    fn db() -> Connection {
        open_memory_connection(&PROFILE_SCHEMA).unwrap()
    }

    #[test]
    fn the_list_holds_no_password() {
        let conn = db();
        let vault = MemoryVault::new();
        add_if_new(
            &conn,
            &vault,
            "https://a.example",
            "alice",
            &Secret::new("very-secret-pw"),
        )
        .unwrap();
        let listed = list(&conn).unwrap();
        assert_eq!(listed.len(), 1);
        let json = serde_json::to_string(&listed).unwrap();
        assert!(json.contains("alice"));
        assert!(!json.contains("very-secret-pw"));
        assert!(!json.contains("secret"));
    }

    #[test]
    fn a_stored_password_is_kept_when_the_same_site_and_user_come_again() {
        let conn = db();
        let vault = MemoryVault::new();
        assert!(add_if_new(
            &conn,
            &vault,
            "https://a.example",
            "bob",
            &Secret::new("first")
        )
        .unwrap());
        assert!(!add_if_new(
            &conn,
            &vault,
            "https://a.example",
            "bob",
            &Secret::new("second")
        )
        .unwrap());
        let id = list(&conn).unwrap()[0].id;
        assert_eq!(reveal(&conn, &vault, id).unwrap().expose(), "first");
        // Another user name on the same site is another entry.
        assert!(add_if_new(
            &conn,
            &vault,
            "https://a.example",
            "carol",
            &Secret::new("third")
        )
        .unwrap());
        assert_eq!(list(&conn).unwrap().len(), 2);
    }

    #[test]
    fn reveal_gives_the_password_back_and_an_unknown_id_is_not_found() {
        let conn = db();
        let vault = MemoryVault::new();
        add_if_new(
            &conn,
            &vault,
            "https://a.example",
            "dan",
            &Secret::new("pässword ✓"),
        )
        .unwrap();
        let id = list(&conn).unwrap()[0].id;
        assert_eq!(reveal(&conn, &vault, id).unwrap().expose(), "pässword ✓");
        assert!(matches!(
            reveal(&conn, &vault, id + 99),
            Err(Error::NotFound)
        ));
    }

    #[test]
    fn a_password_from_an_earlier_session_cannot_be_read_after_a_restart() {
        let conn = db();
        let before = MemoryVault::new();
        add_if_new(
            &conn,
            &before,
            "https://a.example",
            "erin",
            &Secret::new("kept"),
        )
        .unwrap();
        let id = list(&conn).unwrap()[0].id;
        // A new run of the session-only vault knows none of the old blobs.
        let after = MemoryVault::new();
        assert!(matches!(reveal(&conn, &after, id), Err(Error::Unreadable)));
        // The entry itself is still listed, so it can be deleted.
        assert_eq!(list(&conn).unwrap().len(), 1);
    }

    #[test]
    fn delete_removes_one_entry_and_delete_all_counts_the_rest() {
        let conn = db();
        let vault = MemoryVault::new();
        for user in ["a", "b", "c"] {
            add_if_new(&conn, &vault, "https://s.example", user, &Secret::new("pw")).unwrap();
        }
        let first = list(&conn).unwrap()[0].id;
        assert!(delete(&conn, &vault, first).unwrap());
        assert!(!delete(&conn, &vault, first).unwrap(), "already gone");
        assert_eq!(delete_all(&conn, &vault).unwrap(), 2);
        assert!(list(&conn).unwrap().is_empty());
        assert_eq!(delete_all(&conn, &vault).unwrap(), 0);
    }

    /// A session vault that keeps a record of the blobs it is asked to forget.
    #[derive(Default)]
    struct Forgets {
        inner: MemoryVault,
        forgotten: Mutex<Vec<Vec<u8>>>,
    }

    impl SecretVault for Forgets {
        fn protect(&self, secret: &Secret) -> std::result::Result<Vec<u8>, VaultError> {
            self.inner.protect(secret)
        }
        fn unprotect(&self, blob: &[u8]) -> std::result::Result<Secret, VaultError> {
            self.inner.unprotect(blob)
        }
        fn description(&self) -> &'static str {
            self.inner.description()
        }
        fn is_persistent(&self) -> bool {
            self.inner.is_persistent()
        }
        fn forget(&self, blob: &[u8]) {
            self.forgotten.lock().unwrap().push(blob.to_vec());
            self.inner.forget(blob);
        }
    }

    #[test]
    fn delete_and_clear_have_the_vault_forget_each_password_they_remove() {
        let conn = db();
        let vault = Forgets::default();
        for user in ["a", "b", "c"] {
            add_if_new(&conn, &vault, "https://s.example", user, &Secret::new("pw")).unwrap();
        }
        let blobs: Vec<Vec<u8>> = {
            let mut stmt = conn
                .prepare("SELECT secret FROM saved_passwords ORDER BY id")
                .unwrap();
            stmt.query_map([], |row| row.get(0))
                .unwrap()
                .map(|blob| blob.unwrap())
                .collect()
        };
        let first = list(&conn).unwrap()[0].id;
        assert!(delete(&conn, &vault, first).unwrap());
        assert_eq!(*vault.forgotten.lock().unwrap(), vec![blobs[0].clone()]);
        // Nothing removed, nothing forgotten.
        assert!(!delete(&conn, &vault, first).unwrap());
        assert_eq!(vault.forgotten.lock().unwrap().len(), 1);
        assert_eq!(delete_all(&conn, &vault).unwrap(), 2);
        assert_eq!(*vault.forgotten.lock().unwrap(), blobs);
    }

    #[test]
    fn a_password_the_vault_cannot_read_is_replaced_by_the_import() {
        let conn = db();
        let before = MemoryVault::new();
        add_if_new(
            &conn,
            &before,
            "https://a.example",
            "fay",
            &Secret::new("old"),
        )
        .unwrap();
        // After a restart the session vault cannot read that blob: the new
        // password replaces it and counts as stored.
        let after = MemoryVault::new();
        assert!(add_if_new(
            &conn,
            &after,
            "https://a.example",
            "fay",
            &Secret::new("new")
        )
        .unwrap());
        let listed = list(&conn).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(reveal(&conn, &after, listed[0].id).unwrap().expose(), "new");
        // Readable now, so a repeat is a duplicate again.
        assert!(!add_if_new(
            &conn,
            &after,
            "https://a.example",
            "fay",
            &Secret::new("third")
        )
        .unwrap());
        // A damaged blob is replaced the same way.
        conn.execute("UPDATE saved_passwords SET secret = X'00'", [])
            .unwrap();
        assert!(add_if_new(
            &conn,
            &after,
            "https://a.example",
            "fay",
            &Secret::new("again")
        )
        .unwrap());
        assert_eq!(
            reveal(&conn, &after, listed[0].id).unwrap().expose(),
            "again"
        );
        assert_eq!(list(&conn).unwrap().len(), 1);
    }

    /// A vault whose operating system refuses to give a password back.
    struct OsRefuses;

    impl SecretVault for OsRefuses {
        fn protect(&self, _secret: &Secret) -> std::result::Result<Vec<u8>, VaultError> {
            Ok(vec![1, 2, 3])
        }
        fn unprotect(&self, _blob: &[u8]) -> std::result::Result<Secret, VaultError> {
            Err(VaultError::Os("access denied".into()))
        }
        fn description(&self) -> &'static str {
            "refuses"
        }
        fn is_persistent(&self) -> bool {
            true
        }
    }

    #[test]
    fn a_transient_os_refusal_does_not_replace_a_saved_password() {
        let conn = db();
        add_if_new(
            &conn,
            &OsRefuses,
            "https://a.example",
            "gil",
            &Secret::new("old"),
        )
        .unwrap();
        let before: Vec<u8> = conn
            .query_row("SELECT secret FROM saved_passwords", [], |row| row.get(0))
            .unwrap();
        let err = add_if_new(
            &conn,
            &OsRefuses,
            "https://a.example",
            "gil",
            &Secret::new("new"),
        )
        .unwrap_err();
        assert!(matches!(err, Error::Unreadable), "{err:?}");
        let after: Vec<u8> = conn
            .query_row("SELECT secret FROM saved_passwords", [], |row| row.get(0))
            .unwrap();
        assert_eq!(before, after);
    }

    #[test]
    fn an_os_refusal_to_read_a_password_is_the_unreadable_error() {
        let conn = db();
        add_if_new(
            &conn,
            &OsRefuses,
            "https://a.example",
            "gil",
            &Secret::new("p"),
        )
        .unwrap();
        let id = list(&conn).unwrap()[0].id;
        let err = reveal(&conn, &OsRefuses, id).unwrap_err();
        assert!(matches!(err, Error::Unreadable), "{err:?}");
        assert_eq!(err.code(), "password_unreadable");
    }
}
