//! Writing the saved passwords out as CSV, in the columns Chrome and Edge
//! export (`name,url,username,password`), so that any browser - and this
//! one's own import - can read the file back.

use rusqlite::Connection;
use zeroize::Zeroizing;

use super::{store, Result};
use crate::security::SecretVault;

/// What an export holds.
pub struct Exported {
    /// The file's text. It holds every password in clear and is wiped when
    /// dropped.
    pub text: Zeroizing<String>,
    /// Passwords written.
    pub count: usize,
    /// Saved passwords the vault could not read, left out.
    pub unreadable: usize,
}

/// One CSV field, quoted when it has to be. A field that a spreadsheet would
/// take for a formula (`=`, `+`, `-`, `@`, `\t` first) is quoted too, but kept as it
/// is: the file is for browsers, which read it back exactly.
fn field(out: &mut String, value: &str) {
    if value.contains([',', '"', '\n', '\r']) || value.starts_with([' ', '=', '+', '-', '@', '\t'])
    {
        out.push('"');
        // Stream directly into the caller's Zeroizing buffer so passwords
        // containing quotes never create an unzeroized heap copy.
        let mut rest = value;
        while let Some(pos) = rest.find('"') {
            out.push_str(&rest[..pos]);
            out.push_str("\"\"");
            rest = &rest[pos + 1..];
        }
        out.push_str(rest);
        out.push('"');
    } else {
        out.push_str(value);
    }
}

/// Every saved password the vault can read, as CSV text, fetched in one query.
pub fn export_csv(conn: &Connection, vault: &dyn SecretVault) -> Result<Exported> {
    let mut text = Zeroizing::new(String::from("name,url,username,password\r\n"));
    let mut count = 0;
    let mut unreadable = 0;
    store::visit_secrets(conn, |(site, username, blob)| {
        let password = match vault.unprotect(&blob) {
            Ok(password) => password,
            Err(_) => {
                unreadable += 1;
                return;
            }
        };
        let parsed = url::Url::parse(&site).ok();
        let name = parsed
            .as_ref()
            .and_then(url::Url::host_str)
            .unwrap_or(&site);
        field(&mut text, name);
        text.push(',');
        field(&mut text, &site);
        text.push(',');
        field(&mut text, &username);
        text.push(',');
        field(&mut text, password.expose());
        text.push_str("\r\n");
        count += 1;
    })?;
    Ok(Exported {
        text,
        count,
        unreadable,
    })
}

/// Writes `text` to a new file `<stem>-<time>.csv` in `folder`, never over
/// an existing file. Syncs the file before returning and removes the partial
/// file if writing or syncing fails.
pub fn write_new_file(
    folder: &std::path::Path,
    stem: &str,
    text: &str,
) -> std::io::Result<std::path::PathBuf> {
    use std::io::Write;
    if stem.is_empty() || stem.contains(['/', '\\', ':']) || stem.chars().any(char::is_control) {
        return Err(std::io::ErrorKind::InvalidInput.into());
    }
    std::fs::create_dir_all(folder)?;
    let stamp = crate::storage::now_ms() / 1000;
    for attempt in 0..20 {
        let name = if attempt == 0 {
            format!("{stem}-{stamp}.csv")
        } else {
            format!("{stem}-{stamp}-{attempt}.csv")
        };
        let path = folder.join(name);
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        match options.open(&path) {
            Ok(mut file) => {
                if let Err(err) = file
                    .write_all(text.as_bytes())
                    .and_then(|()| file.sync_all())
                {
                    drop(file);
                    if let Err(error) = std::fs::remove_file(&path) {
                        tracing::error!(%error, "partial password export could not be removed");
                    }
                    return Err(err);
                }
                return Ok(path);
            }
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }
    }
    Err(std::io::Error::other("no free file name"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::security::{vault::MemoryVault, Secret};
    use crate::storage::{open_memory_connection, PROFILE_SCHEMA};

    #[test]
    fn an_export_is_read_back_by_the_import_exactly() {
        let conn = open_memory_connection(&PROFILE_SCHEMA).unwrap();
        let vault = MemoryVault::new();
        let tricky = "p,\"w\"\n=1+2";
        store::save(
            &conn,
            &vault,
            "https://a.example",
            "ann",
            &Secret::new(tricky),
        )
        .unwrap();
        store::save(
            &conn,
            &vault,
            "http://b.example:8080",
            "",
            &Secret::new("-x"),
        )
        .unwrap();
        let exported = export_csv(&conn, &vault).unwrap();
        assert_eq!(exported.count, 2);
        assert_eq!(exported.unreadable, 0);
        assert!(exported.text.starts_with("name,url,username,password\r\n"));

        let mut other = open_memory_connection(&PROFILE_SCHEMA).unwrap();
        let report = crate::passwords::import_csv(&mut other, &vault, &exported.text).unwrap();
        assert_eq!(report.imported, 2);
        let listed = store::list(&other).unwrap();
        let a = listed
            .iter()
            .find(|e| e.site == "https://a.example")
            .unwrap();
        assert_eq!(
            store::reveal(&other, &vault, a.id).unwrap().expose(),
            tricky
        );
        let b = listed
            .iter()
            .find(|e| e.site == "http://b.example:8080")
            .unwrap();
        assert_eq!(b.username, "");
        assert_eq!(store::reveal(&other, &vault, b.id).unwrap().expose(), "-x");
    }

    #[test]
    fn an_export_file_never_replaces_another() {
        let dir = std::env::temp_dir().join(format!("vel-pw-export-{}", std::process::id()));
        let one = write_new_file(&dir, "velocity-passwords", "a").unwrap();
        let two = write_new_file(&dir, "velocity-passwords", "b").unwrap();
        assert_ne!(one, two);
        assert_eq!(std::fs::read_to_string(&one).unwrap(), "a");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn export_csv_skips_unreadable_entries_and_quotes_quotes_and_formulas() {
        let conn = open_memory_connection(&PROFILE_SCHEMA).unwrap();
        let old_vault = MemoryVault::new();
        let vault = MemoryVault::new();
        store::save(
            &conn,
            &old_vault,
            "https://unreadable.example",
            "old",
            &Secret::new("lost"),
        )
        .unwrap();
        store::save(
            &conn,
            &vault,
            "https://quoted.example",
            "=cmd",
            &Secret::new("a\"b\"\"c"),
        )
        .unwrap();
        store::save(
            &conn,
            &vault,
            "https://tab.example",
            "\t=1",
            &Secret::new("pw"),
        )
        .unwrap();
        let exported = export_csv(&conn, &vault).unwrap();
        assert_eq!(exported.count, 2);
        assert_eq!(exported.unreadable, 1);
        assert!(exported
            .text
            .contains("quoted.example,https://quoted.example,\"=cmd\",\"a\"\"b\"\"\"\"c\"\r\n"));
        assert!(exported
            .text
            .contains("tab.example,https://tab.example,\"\t=1\",pw\r\n"));
        assert!(!exported.text.contains("unreadable.example"));
    }

    #[test]
    fn write_new_file_persists_content_cleanly_in_temp_dir() {
        let dir = tempfile::tempdir().unwrap();
        let path = write_new_file(dir.path(), "velocity-passwords", "h,u\r\na,b\r\n").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "h,u\r\na,b\r\n");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
    }
}
