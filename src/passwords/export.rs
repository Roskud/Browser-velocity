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
/// take for a formula (`=`, `+`, `-`, `@` first) is quoted too, but kept as it
/// is: the file is for browsers, which read it back exactly.
fn field(out: &mut String, value: &str) {
    if value.contains([',', '"', '\n', '\r']) || value.starts_with([' ', '=', '+', '-', '@']) {
        out.push('"');
        out.push_str(&value.replace('"', "\"\""));
        out.push('"');
    } else {
        out.push_str(value);
    }
}

/// The name column of a site, as Chrome writes it: the host.
fn name_of(site: &str) -> String {
    url::Url::parse(site)
        .ok()
        .and_then(|url| url.host_str().map(str::to_string))
        .unwrap_or_else(|| site.to_string())
}

/// Every saved password the vault can read, as CSV text.
pub fn export_csv(conn: &Connection, vault: &dyn SecretVault) -> Result<Exported> {
    let mut text = Zeroizing::new(String::from("name,url,username,password\r\n"));
    let mut count = 0;
    let mut unreadable = 0;
    for entry in store::list(conn)? {
        let password = match store::reveal(conn, vault, entry.id) {
            Ok(password) => password,
            Err(super::Error::Unreadable) => {
                unreadable += 1;
                continue;
            }
            Err(err) => return Err(err),
        };
        field(&mut text, &name_of(&entry.site));
        text.push(',');
        field(&mut text, &entry.site);
        text.push(',');
        field(&mut text, &entry.username);
        text.push(',');
        field(&mut text, password.expose());
        text.push_str("\r\n");
        count += 1;
    }
    Ok(Exported {
        text,
        count,
        unreadable,
    })
}

/// Writes `text` to a new file `<stem>-<time>.csv` in `folder`, never over
/// an existing file.
pub fn write_new_file(
    folder: &std::path::Path,
    stem: &str,
    text: &str,
) -> std::io::Result<std::path::PathBuf> {
    use std::io::Write;
    std::fs::create_dir_all(folder)?;
    let stamp = crate::storage::now_ms() / 1000;
    for attempt in 0..20 {
        let name = if attempt == 0 {
            format!("{stem}-{stamp}.csv")
        } else {
            format!("{stem}-{stamp}-{attempt}.csv")
        };
        let path = folder.join(name);
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(mut file) => {
                file.write_all(text.as_bytes())?;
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
}
