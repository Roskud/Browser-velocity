//! The saved passwords table: what the Settings page lists, reveals and
//! deletes. Only [`reveal`] hands a password out, and only as a [`Secret`].

use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;
use zeroize::Zeroizing;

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
    Ok(search(conn, "", usize::MAX)?.passwords)
}

#[derive(Serialize)]
pub struct SearchPage {
    pub passwords: Vec<SavedPassword>,
    pub total: usize,
    pub matched: usize,
}

fn row_str<'a>(row: &'a rusqlite::Row<'_>, col: usize) -> rusqlite::Result<&'a str> {
    let value = row.get_ref(col)?;
    value.as_str().map_err(|err| {
        rusqlite::Error::FromSqlConversionFailure(col, value.data_type(), Box::new(err))
    })
}

/// Case-insensitive substring check matching `haystack.to_lowercase().contains(lower_needle)`
/// without allocating when both inputs are ASCII.
fn contains_lower(haystack: &str, lower_needle: &str) -> bool {
    if haystack.is_ascii() && lower_needle.is_ascii() {
        let h = haystack.as_bytes();
        let n = lower_needle.as_bytes();
        return n.is_empty()
            || (n.len() <= h.len() && h.windows(n.len()).any(|w| w.eq_ignore_ascii_case(n)));
    }
    haystack.to_lowercase().contains(lower_needle)
}

/// Stream metadata in display order. Never select the protected blob, and avoid
/// allocating Strings for rows that are filtered out or past `limit`.
pub fn search(conn: &Connection, query: &str, limit: usize) -> Result<SearchPage> {
    let folded = query.to_lowercase();
    let mut words: Vec<&str> = Vec::new();
    for word in folded.split_whitespace() {
        if !words.contains(&word) {
            words.push(word);
        }
    }
    let mut page = SearchPage {
        passwords: Vec::new(),
        total: 0,
        matched: 0,
    };
    let mut stmt = conn.prepare_cached(
        "SELECT id, site, username, created_ms FROM saved_passwords
         ORDER BY site, username COLLATE NOCASE, id",
    )?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        page.total += 1;
        if !words.is_empty() {
            let site = row_str(row, 1)?;
            let username = row_str(row, 2)?;
            if !words
                .iter()
                .all(|word| contains_lower(site, word) || contains_lower(username, word))
            {
                continue;
            }
        }
        page.matched += 1;
        if page.passwords.len() < limit {
            page.passwords.push(SavedPassword {
                id: row.get(0)?,
                site: row.get(1)?,
                username: row.get(2)?,
                created_ms: row.get(3)?,
            });
        }
    }
    Ok(page)
}

/// Borrow only during the callback. SQLite owns the protected blob, so
/// export does not create another copy of it, the username or the site.
pub(crate) fn visit_secrets(
    conn: &Connection,
    mut visit: impl FnMut(&str, &str, &[u8]),
) -> Result<()> {
    let mut stmt = conn.prepare_cached(
        "SELECT site, username, secret FROM saved_passwords
         ORDER BY site, username COLLATE NOCASE, id",
    )?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let value = row.get_ref(2)?;
        let blob = value.as_blob().map_err(|err| {
            rusqlite::Error::FromSqlConversionFailure(2, value.data_type(), Box::new(err))
        })?;
        visit(row_str(row, 0)?, row_str(row, 1)?, blob);
    }
    Ok(())
}

#[cfg(test)]
type StoredSecretRow = (String, String, Zeroizing<Vec<u8>>);

#[cfg(test)]
fn list_with_secrets(conn: &Connection) -> Result<Vec<StoredSecretRow>> {
    let mut rows = Vec::new();
    visit_secrets(conn, |site, username, blob| {
        rows.push((
            site.to_owned(),
            username.to_owned(),
            Zeroizing::new(blob.to_vec()),
        ));
    })?;
    Ok(rows)
}

/// The password of one entry, as the vault gives it back. The caller shows
/// or copies it and lets it go; nothing here keeps or logs it.
pub fn reveal(conn: &Connection, vault: &dyn SecretVault, id: i64) -> Result<Secret> {
    let mut stmt = conn.prepare_cached("SELECT secret FROM saved_passwords WHERE id = ?1")?;
    let mut rows = stmt.query([id])?;
    let row = rows.next()?.ok_or(Error::NotFound)?;
    let value = row.get_ref(0)?;
    let blob = value.as_blob().map_err(|err| {
        rusqlite::Error::FromSqlConversionFailure(0, value.data_type(), Box::new(err))
    })?;
    vault.unprotect(blob).map_err(read_error)
}

#[derive(serde::Serialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct HealthReport {
    pub total: usize,
    pub weak: usize,
    pub reused_groups: usize,
    pub reused_entries: usize,
    pub unreadable: usize,
}

/// Checks password strength and reuse strictly inside memory on the DB thread.
/// Plaintext secrets are wiped on drop and never leave this function.
pub fn audit(conn: &Connection, vault: &dyn SecretVault) -> Result<HealthReport> {
    let mut report = HealthReport {
        total: 0,
        weak: 0,
        reused_groups: 0,
        reused_entries: 0,
        unreadable: 0,
    };
    #[derive(PartialEq, Eq)]
    struct SecretKey(Zeroizing<Vec<u8>>);
    impl std::hash::Hash for SecretKey {
        fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
            self.0.as_slice().hash(state);
        }
    }
    let mut seen: std::collections::HashMap<SecretKey, usize> = std::collections::HashMap::new();
    visit_secrets(conn, |_, _, blob| {
        report.total += 1;
        match vault.unprotect(blob) {
            Ok(secret) => {
                let text = secret.expose();
                if super::assist::strength_score(text) <= 1 {
                    report.weak += 1;
                }
                let key = SecretKey(Zeroizing::new(text.as_bytes().to_vec()));
                *seen.entry(key).or_insert(0) += 1;
            }
            Err(_) => {
                report.unreadable += 1;
            }
        }
    })?;
    for count in seen.values() {
        if *count > 1 {
            report.reused_groups += 1;
            report.reused_entries += *count;
        }
    }
    Ok(report)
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
    if let Some(old_blob) = &stored {
        conn.prepare_cached(
            "UPDATE saved_passwords SET secret = ?3, created_ms = ?4
             WHERE site = ?1 AND username = ?2",
        )?
        .execute(params![site, username, secret, now_ms()])?;
        vault.forget(old_blob);
    } else {
        conn.prepare_cached(
            "INSERT INTO saved_passwords (site, username, secret, created_ms)
             VALUES (?1, ?2, ?3, ?4)",
        )?
        .execute(params![site, username, secret, now_ms()])?;
    }
    Ok(true)
}

/// The saved passwords of any of `sites`, as the list shows them: the
/// accounts a page of one of those sites may be filled with.
pub fn for_sites(conn: &Connection, sites: &[String]) -> Result<Vec<SavedPassword>> {
    let mut found = Vec::new();
    let mut stmt = conn.prepare_cached(
        "SELECT id, site, username, created_ms FROM saved_passwords
         WHERE site = ?1 ORDER BY username COLLATE NOCASE, id",
    )?;
    for site in sites {
        let rows = stmt.query_map([site], |row| {
            Ok(SavedPassword {
                id: row.get(0)?,
                site: row.get(1)?,
                username: row.get(2)?,
                created_ms: row.get(3)?,
            })
        })?;
        for row in rows {
            let row = row?;
            // The same user name under two spellings of the site (with and
            // without "www.") is offered once: the exact site comes first.
            if !found
                .iter()
                .any(|seen: &SavedPassword| seen.username == row.username)
            {
                found.push(row);
            }
        }
    }
    Ok(found)
}

/// What saving a password just used to sign in would do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SaveOutcome {
    /// The site and user name already have exactly this password.
    Known,
    /// The site has no password for this user name yet.
    New,
    /// The site has another password for this user name.
    Changed,
}

/// Returns whether a saved password already exists for `site` and `username`
/// without decrypting its secret blob.
pub fn exists(conn: &Connection, site: &str, username: &str) -> Result<bool> {
    let found: bool = conn
        .prepare_cached(
            "SELECT EXISTS(SELECT 1 FROM saved_passwords WHERE site = ?1 AND username = ?2)",
        )?
        .query_row(params![site, username], |row| row.get(0))?;
    Ok(found)
}

/// Compares a password used to sign in with what is saved for the site and
/// user name. A saved password the vault cannot read counts as changed, so
/// that the user can save the one that works.
pub fn compare(
    conn: &Connection,
    vault: &dyn SecretVault,
    site: &str,
    username: &str,
    password: &Secret,
) -> Result<SaveOutcome> {
    let stored: Option<Vec<u8>> = conn
        .prepare_cached("SELECT secret FROM saved_passwords WHERE site = ?1 AND username = ?2")?
        .query_row(params![site, username], |row| row.get(0))
        .optional()?;
    let Some(blob) = stored else {
        return Ok(SaveOutcome::New);
    };
    match vault.unprotect(&blob) {
        Ok(saved) if saved == *password => Ok(SaveOutcome::Known),
        Ok(_) => Ok(SaveOutcome::Changed),
        Err(err @ VaultError::Os(_)) => Err(read_error(err)),
        Err(_) => Ok(SaveOutcome::Changed),
    }
}

/// Saves a password for the site and user name, replacing the one saved
/// before, if any. Returns the entry's id.
pub fn save(
    conn: &Connection,
    vault: &dyn SecretVault,
    site: &str,
    username: &str,
    password: &Secret,
) -> Result<i64> {
    let secret = vault.protect(password).map_err(write_error)?;
    let old: Option<(i64, Vec<u8>)> = conn
        .prepare_cached("SELECT id, secret FROM saved_passwords WHERE site = ?1 AND username = ?2")?
        .query_row(params![site, username], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })
        .optional()?;
    if let Some((id, blob)) = old {
        conn.prepare_cached(
            "UPDATE saved_passwords SET secret = ?2, created_ms = ?3 WHERE id = ?1",
        )?
        .execute(params![id, secret, now_ms()])?;
        vault.forget(&blob);
        return Ok(id);
    }
    conn.prepare_cached(
        "INSERT INTO saved_passwords (site, username, secret, created_ms)
         VALUES (?1, ?2, ?3, ?4)",
    )?
    .execute(params![site, username, secret, now_ms()])?;
    Ok(conn.last_insert_rowid())
}

/// Changes the site, the user name and, if given, the password of entry
/// `id`. Another entry with the same site and user name is
/// [`Error::Duplicate`].
pub fn update(
    conn: &Connection,
    vault: &dyn SecretVault,
    id: i64,
    site: &str,
    username: &str,
    password: Option<&Secret>,
) -> Result<()> {
    let old: Vec<u8> = conn
        .prepare_cached("SELECT secret FROM saved_passwords WHERE id = ?1")?
        .query_row([id], |row| row.get(0))
        .optional()?
        .ok_or(Error::NotFound)?;
    let taken: Option<i64> = conn
        .prepare_cached(
            "SELECT id FROM saved_passwords WHERE site = ?1 AND username = ?2 AND id <> ?3",
        )?
        .query_row(params![site, username, id], |row| row.get(0))
        .optional()?;
    if taken.is_some() {
        return Err(Error::Duplicate);
    }
    match password {
        Some(password) => {
            let secret = vault.protect(password).map_err(write_error)?;
            conn.prepare_cached(
                "UPDATE saved_passwords SET site = ?2, username = ?3, secret = ?4 WHERE id = ?1",
            )?
            .execute(params![id, site, username, secret])?;
            vault.forget(&old);
        }
        None => {
            conn.prepare_cached(
                "UPDATE saved_passwords SET site = ?2, username = ?3
                 WHERE id = ?1 AND (site IS NOT ?2 OR username IS NOT ?3)",
            )?
            .execute(params![id, site, username])?;
        }
    }
    Ok(())
}

fn with_savepoint<T>(conn: &Connection, name: &str, body: impl FnOnce() -> Result<T>) -> Result<T> {
    conn.execute_batch(&format!("SAVEPOINT {name}"))?;
    match body() {
        Ok(value) => {
            if let Err(err) = conn.execute_batch(&format!("RELEASE {name}")) {
                let _ = conn.execute_batch(&format!("ROLLBACK TO {name}; RELEASE {name}"));
                return Err(err.into());
            }
            Ok(value)
        }
        Err(err) => {
            let _ = conn.execute_batch(&format!("ROLLBACK TO {name}; RELEASE {name}"));
            Err(err)
        }
    }
}

/// Deletes one entry, and has the vault forget its password only after the
/// database deletion succeeds. Returns false if there was no such entry.
pub fn delete(conn: &Connection, vault: &dyn SecretVault, id: i64) -> Result<bool> {
    let removed_blob = with_savepoint(conn, "password_delete", || {
        let blob: Option<Vec<u8>> = conn
            .prepare_cached("SELECT secret FROM saved_passwords WHERE id = ?1")?
            .query_row([id], |row| row.get(0))
            .optional()?;
        let Some(blob) = blob else {
            return Ok(None);
        };
        let removed = conn
            .prepare_cached("DELETE FROM saved_passwords WHERE id = ?1")?
            .execute([id])?;
        Ok((removed > 0).then_some(blob))
    })?;
    if let Some(blob) = removed_blob {
        vault.forget(&blob);
        Ok(true)
    } else {
        Ok(false)
    }
}

/// Deletes every entry, and has the vault forget their passwords only after
/// the database deletion succeeds; returns how many there were.
pub fn delete_all(conn: &Connection, vault: &dyn SecretVault) -> Result<usize> {
    let (blobs, removed) = with_savepoint(conn, "password_delete_all", || {
        let blobs: Vec<Vec<u8>> = conn
            .prepare_cached("SELECT secret FROM saved_passwords ORDER BY id")?
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        let removed = conn.execute("DELETE FROM saved_passwords", [])?;
        Ok((blobs, removed))
    })?;
    for blob in &blobs {
        vault.forget(blob);
    }
    Ok(removed)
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
    fn search_counts_all_matches_and_limits_ordered_metadata() {
        let conn = db();
        for user in ["Анна2", "Анна1", "other"] {
            conn.execute("INSERT INTO saved_passwords(site,username,secret,created_ms) VALUES('example.org', ?1, x'01', 1)", [user]).unwrap();
        }
        let page = search(&conn, " АННА   Examp ", 1).unwrap();
        assert_eq!((page.total, page.matched, page.passwords.len()), (3, 2, 1));
        assert_eq!(page.passwords[0].username, "Анна1");
        assert_eq!(
            search(&conn, " ", 200).unwrap().passwords,
            list(&conn).unwrap()
        );
        assert_eq!(search(&conn, "absent", 200).unwrap().matched, 0);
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
    fn a_sign_in_is_compared_saved_and_replaced() {
        let conn = db();
        let vault = MemoryVault::new();
        let pw = Secret::new("one");
        assert_eq!(
            compare(&conn, &vault, "https://a.example", "ann", &pw).unwrap(),
            SaveOutcome::New
        );
        let id = save(&conn, &vault, "https://a.example", "ann", &pw).unwrap();
        assert_eq!(
            compare(&conn, &vault, "https://a.example", "ann", &pw).unwrap(),
            SaveOutcome::Known
        );
        let two = Secret::new("two");
        assert_eq!(
            compare(&conn, &vault, "https://a.example", "ann", &two).unwrap(),
            SaveOutcome::Changed
        );
        // Saving again replaces the password of the same entry.
        assert_eq!(
            save(&conn, &vault, "https://a.example", "ann", &two).unwrap(),
            id
        );
        assert_eq!(reveal(&conn, &vault, id).unwrap().expose(), "two");
        assert_eq!(list(&conn).unwrap().len(), 1);
    }

    #[test]
    fn the_accounts_of_several_spellings_of_a_site_are_offered_once_each() {
        let conn = db();
        let vault = MemoryVault::new();
        let pw = Secret::new("x");
        save(&conn, &vault, "https://www.a.example", "ann", &pw).unwrap();
        save(&conn, &vault, "https://a.example", "ann", &pw).unwrap();
        save(&conn, &vault, "http://a.example", "bob", &pw).unwrap();
        save(&conn, &vault, "https://b.example", "eve", &pw).unwrap();
        let sites = crate::passwords::assist::candidate_sites("https://a.example");
        let found = for_sites(&conn, &sites).unwrap();
        let names: Vec<(&str, &str)> = found
            .iter()
            .map(|saved| (saved.site.as_str(), saved.username.as_str()))
            .collect();
        assert_eq!(
            names,
            vec![("https://a.example", "ann"), ("http://a.example", "bob")]
        );
    }

    #[test]
    fn an_entry_is_edited_unless_another_has_its_site_and_user() {
        let conn = db();
        let vault = MemoryVault::new();
        let a = save(&conn, &vault, "https://a.example", "ann", &Secret::new("1")).unwrap();
        save(&conn, &vault, "https://a.example", "bob", &Secret::new("2")).unwrap();
        assert!(matches!(
            update(&conn, &vault, a, "https://a.example", "bob", None),
            Err(Error::Duplicate)
        ));
        update(&conn, &vault, a, "https://a.example", "anna", None).unwrap();
        assert_eq!(reveal(&conn, &vault, a).unwrap().expose(), "1");
        update(
            &conn,
            &vault,
            a,
            "https://c.example",
            "anna",
            Some(&Secret::new("3")),
        )
        .unwrap();
        assert_eq!(reveal(&conn, &vault, a).unwrap().expose(), "3");
        assert!(matches!(
            update(&conn, &vault, 999, "https://c.example", "x", None),
            Err(Error::NotFound)
        ));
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

    #[test]
    fn failed_delete_and_delete_all_do_not_forget_vault_blobs() {
        let conn = db();
        let vault = Forgets::default();
        add_if_new(
            &conn,
            &vault,
            "https://a.example",
            "u",
            &Secret::new("keep"),
        )
        .unwrap();
        let id = list(&conn).unwrap()[0].id;
        conn.execute_batch(
            "CREATE TEMP TRIGGER fail_pw_delete BEFORE DELETE ON saved_passwords
             BEGIN SELECT RAISE(ABORT, 'simulated delete failure'); END;",
        )
        .unwrap();

        assert!(delete(&conn, &vault, id).is_err());
        assert!(delete_all(&conn, &vault).is_err());
        assert!(vault.forgotten.lock().unwrap().is_empty());
        assert_eq!(reveal(&conn, &vault, id).unwrap().expose(), "keep");

        conn.execute_batch("DROP TRIGGER fail_pw_delete").unwrap();
        assert!(delete(&conn, &vault, id).unwrap());
        assert_eq!(vault.forgotten.lock().unwrap().len(), 1);
    }

    #[test]
    fn add_if_new_forgets_replaced_unreadable_blob() {
        let conn = db();
        let vault = Forgets::default();
        add_if_new(
            &conn,
            &vault,
            "https://a.example",
            "user",
            &Secret::new("old"),
        )
        .unwrap();
        let corrupt = vec![0xDE, 0xAD, 0xBE, 0xEF];
        conn.execute(
            "UPDATE saved_passwords SET secret = ?1",
            [corrupt.as_slice()],
        )
        .unwrap();
        assert!(add_if_new(
            &conn,
            &vault,
            "https://a.example",
            "user",
            &Secret::new("fresh"),
        )
        .unwrap());
        assert_eq!(*vault.forgotten.lock().unwrap(), vec![corrupt]);
        let id = list(&conn).unwrap()[0].id;
        assert_eq!(reveal(&conn, &vault, id).unwrap().expose(), "fresh");
    }

    #[test]
    fn list_with_secrets_returns_rows_in_display_order() {
        let conn = db();
        let vault = MemoryVault::new();
        save(&conn, &vault, "https://b.example", "zoe", &Secret::new("3")).unwrap();
        save(&conn, &vault, "https://a.example", "bob", &Secret::new("2")).unwrap();
        save(
            &conn,
            &vault,
            "https://a.example",
            "Alice",
            &Secret::new("1"),
        )
        .unwrap();
        let rows = list_with_secrets(&conn).unwrap();
        let keys: Vec<(&str, &str)> = rows
            .iter()
            .map(|(site, user, _)| (site.as_str(), user.as_str()))
            .collect();
        assert_eq!(
            keys,
            vec![
                ("https://a.example", "Alice"),
                ("https://a.example", "bob"),
                ("https://b.example", "zoe"),
            ]
        );
        assert_eq!(vault.unprotect(&rows[0].2).unwrap().expose(), "1");
    }

    #[test]
    fn failed_save_and_update_do_not_forget_existing_vault_blob() {
        let conn = db();
        let vault = Forgets::default();
        let id = save(
            &conn,
            &vault,
            "https://a.example",
            "ann",
            &Secret::new("orig"),
        )
        .unwrap();
        conn.execute_batch(
            "CREATE TEMP TRIGGER fail_pw_update BEFORE UPDATE ON saved_passwords
             BEGIN SELECT RAISE(ABORT, 'simulated update failure'); END;",
        )
        .unwrap();
        assert!(save(
            &conn,
            &vault,
            "https://a.example",
            "ann",
            &Secret::new("new")
        )
        .is_err());
        assert!(update(
            &conn,
            &vault,
            id,
            "https://a.example",
            "ann",
            Some(&Secret::new("new2"))
        )
        .is_err());
        assert!(vault.forgotten.lock().unwrap().is_empty());
        assert_eq!(reveal(&conn, &vault, id).unwrap().expose(), "orig");
    }

    #[test]
    fn compare_propagates_os_refusal_and_treats_corrupt_blob_as_changed() {
        let conn = db();
        add_if_new(
            &conn,
            &OsRefuses,
            "https://a.example",
            "u",
            &Secret::new("p"),
        )
        .unwrap();
        assert!(matches!(
            compare(
                &conn,
                &OsRefuses,
                "https://a.example",
                "u",
                &Secret::new("p")
            ),
            Err(Error::Unreadable)
        ));

        let mem = MemoryVault::new();
        conn.execute("UPDATE saved_passwords SET secret = X'FF'", [])
            .unwrap();
        assert_eq!(
            compare(&conn, &mem, "https://a.example", "u", &Secret::new("new")).unwrap(),
            SaveOutcome::Changed
        );
        assert!(for_sites(&conn, &[]).unwrap().is_empty());
    }

    #[test]
    fn search_five_thousand_passwords_filters_counts_and_orders_accurately() {
        let conn = db();
        {
            let tx = conn.unchecked_transaction().unwrap();
            let mut insert = tx
                .prepare_cached(
                    "INSERT INTO saved_passwords(site, username, secret, created_ms)
                     VALUES (?1, ?2, x'01', ?3)",
                )
                .unwrap();
            for i in 0..5_000i64 {
                let (site, user) = if i % 10 == 0 {
                    (
                        format!("https://bank-{:03}.example", i % 50),
                        format!("Пользователь_{i:04}"),
                    )
                } else {
                    (
                        format!("https://app-{:03}.example", i % 100),
                        format!("User_{i:04}"),
                    )
                };
                insert.execute(params![site, user, i]).unwrap();
            }
            drop(insert);
            tx.commit().unwrap();
        }
        // Empty search with small limit returns exact total/matched and bounded page.
        let top = search(&conn, "", 25).unwrap();
        assert_eq!(
            (top.total, top.matched, top.passwords.len()),
            (5_000, 5_000, 25)
        );

        // Duplicate and mixed-case ASCII words match across site and username.
        let ascii = search(&conn, "APP-007 app-007 USER_0", 10).unwrap();
        assert_eq!(ascii.total, 5_000);
        assert_eq!(ascii.matched, 10);
        assert_eq!(ascii.passwords.len(), 10);
        assert!(ascii
            .passwords
            .iter()
            .all(|p| p.site.contains("app-007") && p.username.contains("User_0")));

        // Cyrillic case-insensitive cross-field search.
        let cyr = search(&conn, "пользователь bank-000", 5).unwrap();
        assert_eq!(cyr.total, 5_000);
        assert_eq!(cyr.matched, 100);
        assert_eq!(cyr.passwords.len(), 5);
        assert!(cyr
            .passwords
            .iter()
            .all(|p| p.site == "https://bank-000.example"));
    }

    #[test]
    fn search_and_update_handle_boundaries_corrupt_columns_and_self_update() {
        let conn = db();
        let vault = MemoryVault::new();
        let id = save(
            &conn,
            &vault,
            "https://Straße.example",
            "User_İ",
            &Secret::new("pw1"),
        )
        .unwrap();
        // Self-update with same site & username must succeed (not Duplicate).
        update(
            &conn,
            &vault,
            id,
            "https://Straße.example",
            "User_İ",
            Some(&Secret::new("pw2")),
        )
        .unwrap();
        assert_eq!(reveal(&conn, &vault, id).unwrap().expose(), "pw2");
        assert!(matches!(
            reveal(&conn, &vault, i64::MIN),
            Err(Error::NotFound)
        ));
        assert!(matches!(
            reveal(&conn, &vault, i64::MAX),
            Err(Error::NotFound)
        ));

        // limit = 0 still reports exact total and matched counts.
        let zero = search(&conn, "straße", 0).unwrap();
        assert_eq!((zero.total, zero.matched, zero.passwords.len()), (1, 1, 0));

        // Corrupt non-TEXT site column returns a clean SQLite conversion error instead of panicking.
        conn.execute(
            "UPDATE saved_passwords SET site = X'DEADBEEF' WHERE id = ?1",
            [id],
        )
        .unwrap();
        assert!(search(&conn, "user", 10).is_err());
    }

    #[test]
    fn search_unicode_control_chars_and_large_profile_boundaries() {
        let conn = db();
        let vault = MemoryVault::new();
        for i in 0..220usize {
            let (site, user) = match i {
                0 => ("https://example.org", "Пользователь_Ёжик"),
                1 => ("https://www.example.org", "Пользователь_Ёжик"),
                2 => ("https://meta.example", "pct%_\\'\"user"),
                3 => ("https://ctrl.example", "u\t\nname"),
                _ => (
                    if i % 2 == 0 {
                        "https://even.example"
                    } else {
                        "https://odd.example"
                    },
                    "member",
                ),
            };
            let unique_user = if i >= 4 {
                format!("{user}_{i:03}")
            } else {
                user.to_string()
            };
            save(&conn, &vault, site, &unique_user, &Secret::new("pw")).unwrap();
        }

        let all = search(&conn, "   \t\n  ", 50).unwrap();
        assert_eq!(
            (all.total, all.matched, all.passwords.len()),
            (220, 220, 50)
        );

        // Duplicate Cyrillic word folds and matches both exact and www hosts.
        let cyr = search(&conn, "  ЁЖИК  ёжик  ", 10).unwrap();
        assert_eq!(cyr.matched, 2);
        assert_eq!(cyr.passwords.len(), 2);

        // SQL LIKE metacharacters match literally rather than acting as wildcards.
        let meta = search(&conn, "%_\\'", 10).unwrap();
        assert_eq!(meta.matched, 1);
        assert_eq!(meta.passwords[0].site, "https://meta.example");

        // Exact site wins over www spelling when deduplicating usernames in for_sites().
        let offered = for_sites(
            &conn,
            &[
                "https://example.org".to_string(),
                "https://www.example.org".to_string(),
            ],
        )
        .unwrap();
        assert_eq!(offered.len(), 1);
        assert_eq!(offered[0].site, "https://example.org");
    }

    #[test]
    fn reveal_rejects_non_blob_and_update_skips_noop_metadata_write() {
        let conn = db();
        let vault = MemoryVault::new();
        let id = save(
            &conn,
            &vault,
            "https://keep.example",
            "alice",
            &Secret::new("pw"),
        )
        .unwrap();
        let before = conn.total_changes();
        update(&conn, &vault, id, "https://keep.example", "alice", None).unwrap();
        assert_eq!(conn.total_changes(), before);

        update(&conn, &vault, id, "https://moved.example", "alice", None).unwrap();
        assert_eq!(conn.total_changes(), before + 1);
        assert_eq!(reveal(&conn, &vault, id).unwrap().expose(), "pw");

        conn.execute(
            "UPDATE saved_passwords SET secret = 'not-a-blob' WHERE id = ?1",
            [id],
        )
        .unwrap();
        assert!(reveal(&conn, &vault, id).is_err());
    }
}
