//! Imports the saved passwords of a browser's CSV export.
//!
//! Columns are found by their names (Chrome, Edge, Yandex, Opera, Brave and
//! Vivaldi write `name,url,username,password,note`; Firefox writes
//! `url,username,password,...`). A row that cannot be stored is skipped with
//! its line and a [`SkipReason`]; a password already stored for the same site
//! and user name is counted as a duplicate and kept as it is.

use rusqlite::Connection;
use serde::Serialize;

use super::{csv, store, Error, Result, MAX_FILE_BYTES, MAX_ROWS};
use crate::security::{Secret, SecretVault};

/// Why a row was not imported. A fixed set: the page words each one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SkipReason {
    /// The header has no site column (`url`, `origin`, `login_uri` or `website`).
    NoSiteColumn,
    /// The header has no user name column (`username` or `login_username`).
    NoUsernameColumn,
    /// The header has no password column (`password` or `login_password`).
    NoPasswordColumn,
    /// A quoted field is never closed: this record holds the rest of the file.
    UnclosedQuote,
    /// The site is not an address that can be read.
    BadAddress,
    /// The site is an address, but not http or https (`android://`, `chrome://`...).
    NotWebAddress,
    /// The row has no password.
    EmptyPassword,
}

/// A row that was not imported.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Skip {
    /// The line the row starts on; the header is line 1.
    pub line: usize,
    pub reason: SkipReason,
}

/// What an import did, row by row.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize)]
pub struct ImportReport {
    /// Passwords stored by this import.
    pub imported: usize,
    /// Rows whose site and user name already have a stored password.
    pub duplicates: usize,
    pub skipped: Vec<Skip>,
    /// Data rows after the first [`MAX_ROWS`]: counted, not read. Rows that an
    /// unclosed quote swallows are counted by line, as far as they are past
    /// the limit.
    pub not_read: usize,
}

/// Accepted column names, most specific first.
const SITE_COLUMNS: [&str; 4] = ["url", "origin", "login_uri", "website"];
const USERNAME_COLUMNS: [&str; 2] = ["username", "login_username"];
const PASSWORD_COLUMNS: [&str; 2] = ["password", "login_password"];

/// Where the columns the import needs are in the header of a file.
struct Columns {
    site: usize,
    username: usize,
    password: usize,
}

impl Columns {
    fn from_header(header: &[String]) -> std::result::Result<Columns, SkipReason> {
        let find = |candidates: &[&str]| {
            candidates.iter().find_map(|wanted| {
                header
                    .iter()
                    .position(|name| name.trim().eq_ignore_ascii_case(wanted))
            })
        };
        Ok(Columns {
            site: find(&SITE_COLUMNS).ok_or(SkipReason::NoSiteColumn)?,
            username: find(&USERNAME_COLUMNS).ok_or(SkipReason::NoUsernameColumn)?,
            password: find(&PASSWORD_COLUMNS).ok_or(SkipReason::NoPasswordColumn)?,
        })
    }
}

/// The site an address names, as `scheme://host[:port]`: lower case, with
/// no user name, password, path or query. Only http and https.
pub fn normalize_site(raw: &str) -> std::result::Result<String, SkipReason> {
    let trimmed = raw.trim();
    if trimmed.chars().any(char::is_control) {
        return Err(SkipReason::BadAddress);
    }
    let url = url::Url::parse(trimmed).map_err(|_| SkipReason::BadAddress)?;
    let scheme = url.scheme();
    if scheme != "http" && scheme != "https" {
        return Err(SkipReason::NotWebAddress);
    }
    let host = url
        .host_str()
        .filter(|host| !host.is_empty())
        .ok_or(SkipReason::BadAddress)?;
    // The default port of the scheme is not a port of the site.
    Ok(match url.port() {
        Some(port) => format!("{scheme}://{host}:{port}"),
        None => format!("{scheme}://{host}"),
    })
}

/// A row ready to store. The password is a [`Secret`] from the moment it
/// is read.
struct Row {
    site: String,
    username: String,
    password: Secret,
}

/// Reads a row. The password is moved out of the record, not copied; the
/// record wipes what is left of it when it is dropped.
fn read_row(record: &mut csv::Record, columns: &Columns) -> std::result::Result<Row, SkipReason> {
    let site = normalize_site(cell(record, columns.site))?;
    let username = cell(record, columns.username).to_string();
    let password = record
        .fields
        .get_mut(columns.password)
        .map(std::mem::take)
        .unwrap_or_default();
    if password.is_empty() {
        return Err(SkipReason::EmptyPassword);
    }
    Ok(Row {
        site,
        username,
        password: Secret::new(password),
    })
}

/// The text of a field; a row shorter than the header has empty fields at the end.
fn cell(record: &csv::Record, index: usize) -> &str {
    record.fields.get(index).map(String::as_str).unwrap_or("")
}

/// The rows an unclosed quote swallows, counted past the row limit. The quote
/// holds every line after it as one field, so each non-blank line after the
/// first is a row; the rows of `index + 1` on are the ones it swallows.
fn swallowed_past_limit(record: &csv::Record, index: usize) -> usize {
    // The open field is the last one. Its first line is the record's own.
    let lines = record.fields.last().map_or(0, |field| {
        field
            .split(['\r', '\n'])
            .skip(1)
            .filter(|line| !line.trim().is_empty())
            .count()
    });
    let end = index + 1 + lines;
    end.saturating_sub((index + 1).max(MAX_ROWS))
}

/// Imports the passwords of a CSV export into `conn`.
///
/// All or nothing: the rows are stored in one transaction, and an export
/// larger than [`MAX_FILE_BYTES`] is refused before it is read. Past
/// [`MAX_ROWS`] data rows, the rest are counted in [`ImportReport::not_read`].
pub fn import_csv(
    conn: &mut Connection,
    vault: &dyn SecretVault,
    text: &str,
) -> Result<ImportReport> {
    if text.len() > MAX_FILE_BYTES {
        return Err(Error::TooLarge);
    }
    let mut records = csv::records(text);
    let header = records.next().ok_or(Error::NoHeader)?;
    let mut report = ImportReport::default();
    if header.unclosed {
        report.skipped.push(Skip {
            line: header.line,
            reason: SkipReason::UnclosedQuote,
        });
        return Ok(report);
    }
    let columns = match Columns::from_header(&header.fields) {
        Ok(columns) => columns,
        Err(reason) => {
            report.skipped.push(Skip {
                line: header.line,
                reason,
            });
            return Ok(report);
        }
    };
    let tx = conn.transaction()?;
    // Each record wipes its fields when it is dropped, on every path below.
    for (index, mut record) in records.enumerate() {
        if record.unclosed {
            // The quote holds the rest of the file: this row is skipped, and
            // the rows it swallows past the limit are counted as not read.
            report.skipped.push(Skip {
                line: record.line,
                reason: SkipReason::UnclosedQuote,
            });
            report.not_read += swallowed_past_limit(&record, index);
            continue;
        }
        if index >= MAX_ROWS {
            report.not_read += 1;
            continue;
        }
        match read_row(&mut record, &columns) {
            Ok(row) => {
                if store::add_if_new(&tx, vault, &row.site, &row.username, &row.password)? {
                    report.imported += 1;
                } else {
                    report.duplicates += 1;
                }
            }
            Err(reason) => report.skipped.push(Skip {
                line: record.line,
                reason,
            }),
        }
    }
    tx.commit()?;
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::security::{vault::MemoryVault, VaultError};
    use crate::storage::{open_connection, open_memory_connection, PROFILE_SCHEMA};
    use std::fmt::Write as _;

    const CHROME: &str = "name,url,username,password,note\n\
        Example,https://www.example.com/login,alice,hunter2,\n\
        Forum,https://forum.example:8443/sign-in?x=1,bob,\"pa,ss\"\"word\",\n";

    const FIREFOX: &str = "url,username,password,httpRealm,formActionOrigin,guid,timeCreated,timeLastUsed,timePasswordChanged\n\
        https://shop.example,carol,c4rol-pw,,https://shop.example,{1},1,2,3\n";

    fn db() -> Connection {
        open_memory_connection(&PROFILE_SCHEMA).unwrap()
    }

    /// Every stored entry as (site, username, password), read through the vault.
    fn stored(conn: &Connection, vault: &dyn SecretVault) -> Vec<(String, String, String)> {
        store::list(conn)
            .unwrap()
            .into_iter()
            .map(|entry| {
                let password = store::reveal(conn, vault, entry.id).unwrap();
                (entry.site, entry.username, password.expose().to_string())
            })
            .collect()
    }

    #[test]
    fn a_chrome_export_imports_every_row_with_its_password() {
        let mut conn = db();
        let vault = MemoryVault::new();
        let report = import_csv(&mut conn, &vault, CHROME).unwrap();
        assert_eq!(report.imported, 2);
        assert_eq!(report.duplicates, 0);
        assert!(report.skipped.is_empty());
        assert_eq!(report.not_read, 0);
        assert_eq!(
            stored(&conn, &vault),
            vec![
                (
                    "https://forum.example:8443".into(),
                    "bob".into(),
                    "pa,ss\"word".into()
                ),
                (
                    "https://www.example.com".into(),
                    "alice".into(),
                    "hunter2".into()
                ),
            ]
        );
    }

    #[test]
    fn a_firefox_export_imports_every_row() {
        let mut conn = db();
        let vault = MemoryVault::new();
        let report = import_csv(&mut conn, &vault, FIREFOX).unwrap();
        assert_eq!(report.imported, 1);
        assert_eq!(
            stored(&conn, &vault),
            vec![(
                "https://shop.example".into(),
                "carol".into(),
                "c4rol-pw".into()
            )]
        );
    }

    #[test]
    fn column_names_match_in_any_case_and_with_the_other_names() {
        let mut conn = db();
        let vault = MemoryVault::new();
        let text = "Login_URI, LOGIN_USERNAME ,login_password\r\nhttps://a.example,u,p\r\n";
        let report = import_csv(&mut conn, &vault, text).unwrap();
        assert_eq!(report.imported, 1);
        assert_eq!(stored(&conn, &vault)[0].0, "https://a.example");
    }

    #[test]
    fn a_byte_order_mark_and_crlf_are_read() {
        let mut conn = db();
        let vault = MemoryVault::new();
        let text = format!("\u{feff}{}", CHROME.replace('\n', "\r\n"));
        assert_eq!(import_csv(&mut conn, &vault, &text).unwrap().imported, 2);
    }

    #[test]
    fn a_missing_column_is_the_header_line_skip() {
        let vault = MemoryVault::new();
        for (header, reason) in [
            ("name,username,password\n", SkipReason::NoSiteColumn),
            ("url,password\n", SkipReason::NoUsernameColumn),
            ("url,username\n", SkipReason::NoPasswordColumn),
        ] {
            let mut conn = db();
            let text = format!("{header}https://a.example,u,p\n");
            let report = import_csv(&mut conn, &vault, &text).unwrap();
            assert_eq!(report.imported, 0, "{header}");
            assert_eq!(report.skipped, vec![Skip { line: 1, reason }], "{header}");
            assert!(store::list(&conn).unwrap().is_empty());
        }
    }

    #[test]
    fn a_file_without_a_header_is_an_error() {
        let mut conn = db();
        let vault = MemoryVault::new();
        assert!(matches!(
            import_csv(&mut conn, &vault, ""),
            Err(Error::NoHeader)
        ));
        assert!(matches!(
            import_csv(&mut conn, &vault, "\n \r\n"),
            Err(Error::NoHeader)
        ));
    }

    #[test]
    fn each_row_that_cannot_be_stored_is_skipped_with_its_line_and_reason() {
        let mut conn = db();
        let vault = MemoryVault::new();
        let text = "url,username,password\n\
            not an address,u,p\n\
            android://hash@com.example/,u,p\n\
            https://ok.example,u,\n\
            ftp://files.example,u,p\n\
            https://fine.example,u,p\n\
            https://fine2.example,v,q\n";
        let report = import_csv(&mut conn, &vault, text).unwrap();
        assert_eq!(report.imported, 2);
        assert_eq!(
            report.skipped,
            vec![
                Skip {
                    line: 2,
                    reason: SkipReason::BadAddress
                },
                Skip {
                    line: 3,
                    reason: SkipReason::NotWebAddress
                },
                Skip {
                    line: 4,
                    reason: SkipReason::EmptyPassword
                },
                Skip {
                    line: 5,
                    reason: SkipReason::NotWebAddress
                },
            ]
        );
    }

    #[test]
    fn a_row_shorter_than_the_header_has_empty_cells_at_the_end() {
        let mut conn = db();
        let vault = MemoryVault::new();
        // No password cell at all: the row has no password.
        let report = import_csv(
            &mut conn,
            &vault,
            "url,username,password\nhttps://a.example,u\n",
        )
        .unwrap();
        assert_eq!(
            report.skipped,
            vec![Skip {
                line: 2,
                reason: SkipReason::EmptyPassword
            }]
        );
        let report = import_csv(
            &mut conn,
            &vault,
            "url,username,password\nhttps://a.example\n",
        )
        .unwrap();
        assert_eq!(
            report.skipped,
            vec![Skip {
                line: 2,
                reason: SkipReason::EmptyPassword
            }]
        );
    }

    #[test]
    fn a_row_after_a_multi_line_field_reports_its_physical_line() {
        let mut conn = db();
        let vault = MemoryVault::new();
        let text = "name,url,username,password,note\n\
            A,https://a.example,u,p,\"first\nsecond\nthird\"\n\
            B,nope,u,p,\n";
        let report = import_csv(&mut conn, &vault, text).unwrap();
        assert_eq!(
            report.skipped,
            vec![Skip {
                line: 5,
                reason: SkipReason::BadAddress
            }]
        );
    }

    #[test]
    fn an_unclosed_quote_loses_the_rest_of_the_file_and_says_so() {
        let mut conn = db();
        let vault = MemoryVault::new();
        let text = "url,username,password\nhttps://a.example,u,p\nhttps://b.example,\"v,p\nhttps://c.example,w,q\n";
        let report = import_csv(&mut conn, &vault, text).unwrap();
        assert_eq!(report.imported, 1);
        assert_eq!(
            report.skipped,
            vec![Skip {
                line: 3,
                reason: SkipReason::UnclosedQuote
            }]
        );
    }

    #[test]
    fn sites_are_written_as_scheme_host_and_port() {
        for (given, wanted) in [
            ("HTTPS://Example.COM/login?x=1#top", "https://example.com"),
            ("https://user:pw@example.com:443/", "https://example.com"),
            ("http://Example.com:8080/a/b", "http://example.com:8080"),
            ("https://[::1]:8443/x", "https://[::1]:8443"),
            ("  https://spaced.example  ", "https://spaced.example"),
        ] {
            assert_eq!(normalize_site(given).unwrap(), wanted, "{given}");
        }
        assert_eq!(
            normalize_site("chrome://settings"),
            Err(SkipReason::NotWebAddress)
        );
        assert_eq!(normalize_site("example.com"), Err(SkipReason::BadAddress));
        assert_eq!(
            normalize_site("https://exa mple.com"),
            Err(SkipReason::BadAddress)
        );
        for bad in [
            "https://evil.com\r\n.org",
            "https://evil.com\n.org",
            "https://evil.com\t.org",
            "https://evil.com\0.org",
        ] {
            assert_eq!(normalize_site(bad), Err(SkipReason::BadAddress), "{bad:?}");
        }
    }

    #[test]
    fn a_stored_password_is_kept_and_a_repeat_is_a_duplicate() {
        let mut conn = db();
        let vault = MemoryVault::new();
        import_csv(&mut conn, &vault, CHROME).unwrap();
        let again = "url,username,password\n\
            https://www.example.com/other,alice,NEWER\n\
            https://fresh.example,dave,x\n\
            https://fresh.example,dave,y\n";
        let report = import_csv(&mut conn, &vault, again).unwrap();
        // alice's site is stored already (the path does not count), so she is
        // a duplicate; dave is new, and his second row is a duplicate of the first.
        assert_eq!(report.imported, 1);
        assert_eq!(report.duplicates, 2);
        let alice = stored(&conn, &vault)
            .into_iter()
            .find(|(_, user, _)| user == "alice")
            .unwrap();
        assert_eq!(alice.2, "hunter2");
        let dave = stored(&conn, &vault)
            .into_iter()
            .find(|(_, user, _)| user == "dave")
            .unwrap();
        assert_eq!(dave.2, "x");
    }

    #[test]
    fn an_export_over_the_size_limit_is_refused_and_one_at_the_limit_is_read() {
        let mut conn = db();
        let vault = MemoryVault::new();
        let head = "url,username,password,note\nhttps://big.example,u,p,";
        let mut at_limit = String::from(head);
        at_limit.push_str(&"n".repeat(MAX_FILE_BYTES - head.len()));
        assert_eq!(at_limit.len(), MAX_FILE_BYTES);
        assert_eq!(
            import_csv(&mut conn, &vault, &at_limit).unwrap().imported,
            1
        );

        let mut over = at_limit.clone();
        over.push('n');
        assert!(matches!(
            import_csv(&mut conn, &vault, &over),
            Err(Error::TooLarge)
        ));
    }

    #[test]
    fn rows_past_the_row_limit_are_counted_and_not_read() {
        let mut conn = db();
        let vault = MemoryVault::new();
        let mut text = String::from("url,username,password\n");
        for i in 0..MAX_ROWS + 7 {
            writeln!(text, "https://site{i}.example,user,pw{i}").unwrap();
        }
        let report = import_csv(&mut conn, &vault, &text).unwrap();
        assert_eq!(report.imported, MAX_ROWS);
        assert_eq!(report.not_read, 7);
        assert_eq!(store::list(&conn).unwrap().len(), MAX_ROWS);
    }

    /// An export of `MAX_ROWS` plain rows, then a row whose quote is never
    /// closed: it is the row at `index` (0-based data row), with `after` lines
    /// following it that the quote swallows.
    fn export_with_open_quote_at(index: usize, after: usize) -> String {
        let mut text = String::from("url,username,password\n");
        for i in 0..index {
            writeln!(text, "https://site{i}.example,user,pw{i}").unwrap();
        }
        text.push_str("https://open.example,\"quoted,pw\n");
        for i in 0..after {
            writeln!(text, "https://after{i}.example,user,pw{i}").unwrap();
        }
        text
    }

    #[test]
    fn an_unclosed_quote_past_the_row_limit_is_a_skip_and_its_rows_are_not_read() {
        let mut conn = db();
        let vault = MemoryVault::new();
        // The quote opens on the first row past the limit (line MAX_ROWS + 2),
        // and swallows the four rows after it: all five are past the limit.
        let text = export_with_open_quote_at(MAX_ROWS, 4);
        let report = import_csv(&mut conn, &vault, &text).unwrap();
        assert_eq!(report.imported, MAX_ROWS);
        assert_eq!(report.duplicates, 0);
        assert_eq!(
            report.skipped,
            vec![Skip {
                line: MAX_ROWS + 2,
                reason: SkipReason::UnclosedQuote,
            }]
        );
        assert_eq!(report.not_read, 4);
        // Every data row is accounted for: stored, skipped or not read.
        assert_eq!(
            report.imported + report.skipped.len() + report.not_read,
            MAX_ROWS + 5
        );
    }

    #[test]
    fn an_unclosed_quote_that_straddles_the_limit_counts_only_the_rows_past_it() {
        let mut conn = db();
        let vault = MemoryVault::new();
        // The quote opens on the row at MAX_ROWS - 2 and swallows five rows,
        // indexes MAX_ROWS - 1 to MAX_ROWS + 3: four of them are past the limit.
        let text = export_with_open_quote_at(MAX_ROWS - 2, 5);
        let report = import_csv(&mut conn, &vault, &text).unwrap();
        assert_eq!(report.imported, MAX_ROWS - 2);
        assert_eq!(
            report.skipped,
            vec![Skip {
                line: MAX_ROWS,
                reason: SkipReason::UnclosedQuote,
            }]
        );
        assert_eq!(report.not_read, 4);
    }

    /// A vault whose blobs are the password scrambled: if the password itself
    /// reached the database, the raw bytes would show it.
    struct Scramble;

    impl SecretVault for Scramble {
        fn protect(&self, secret: &Secret) -> std::result::Result<Vec<u8>, VaultError> {
            Ok(secret.expose().bytes().map(|byte| byte ^ 0x5a).collect())
        }
        fn unprotect(&self, blob: &[u8]) -> std::result::Result<Secret, VaultError> {
            let bytes: Vec<u8> = blob.iter().map(|byte| byte ^ 0x5a).collect();
            String::from_utf8(bytes)
                .map(Secret::new)
                .map_err(|_| VaultError::Corrupt)
        }
        fn description(&self) -> &'static str {
            "test vault"
        }
        fn is_persistent(&self) -> bool {
            true
        }
    }

    /// The database file and its write-ahead log, as bytes.
    fn raw_database(dir: &std::path::Path) -> Vec<u8> {
        let mut bytes = Vec::new();
        for name in ["velocity.db", "velocity.db-wal"] {
            if let Ok(part) = std::fs::read(dir.join(name)) {
                bytes.extend(part);
            }
        }
        bytes
    }

    fn contains(haystack: &[u8], needle: &[u8]) -> bool {
        haystack
            .windows(needle.len())
            .any(|window| window == needle)
    }

    /// What the scrambling vault stores for `text`.
    fn scrambled(text: &str) -> Vec<u8> {
        text.bytes().map(|byte| byte ^ 0x5a).collect()
    }

    #[test]
    fn the_password_is_not_in_the_database_file_after_an_import() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("velocity.db");
        let marker = "Zq7-pass-Kx93-VELOCITY";
        let export = format!("url,username,password\nhttps://bank.example,ellen,{marker}\n");
        let memory = MemoryVault::new();
        let vaults: [&dyn SecretVault; 2] = [&memory, &Scramble];
        for vault in vaults {
            {
                let mut conn = open_connection(&path, &PROFILE_SCHEMA).unwrap();
                assert_eq!(import_csv(&mut conn, vault, &export).unwrap().imported, 1);
            }
            let raw = raw_database(dir.path());
            assert!(
                contains(&raw, b"https://bank.example"),
                "the scan reads the database"
            );
            assert!(contains(&raw, b"ellen"), "the user name is stored as it is");
            assert!(
                !contains(&raw, marker.as_bytes()),
                "the password must not be in the file"
            );
            std::fs::remove_file(&path).unwrap();
            let _ = std::fs::remove_file(dir.path().join("velocity.db-wal"));
            let _ = std::fs::remove_file(dir.path().join("velocity.db-shm"));
        }
    }

    #[test]
    fn a_deleted_password_is_overwritten_in_the_database_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("velocity.db");
        let marker = "Qr5-deleted-Lm28";
        let stored = scrambled(marker);
        {
            let mut conn = open_connection(&path, &PROFILE_SCHEMA).unwrap();
            let export = format!("url,username,password\nhttps://gone.example,frank,{marker}\n");
            import_csv(&mut conn, &Scramble, &export).unwrap();
            // The vault's blob of the password is in the file before the delete,
            // so the check below means something.
            assert!(contains(&raw_database(dir.path()), &stored));
            let id = store::list(&conn).unwrap()[0].id;
            assert!(store::delete(&conn, &Scramble, id).unwrap());
        }
        assert!(!contains(&raw_database(dir.path()), &stored));
    }

    #[test]
    fn an_import_is_all_or_nothing() {
        let mut conn = db();
        // Two good rows, then a password the vault refuses: nothing is stored.
        struct Refuses;
        impl SecretVault for Refuses {
            fn protect(&self, secret: &Secret) -> std::result::Result<Vec<u8>, VaultError> {
                if secret.expose() == "refused" {
                    Err(VaultError::Os("no".into()))
                } else {
                    Ok(secret.expose().as_bytes().to_vec())
                }
            }
            fn unprotect(&self, blob: &[u8]) -> std::result::Result<Secret, VaultError> {
                Ok(Secret::new(String::from_utf8_lossy(blob).into_owned()))
            }
            fn description(&self) -> &'static str {
                "refuses"
            }
            fn is_persistent(&self) -> bool {
                false
            }
        }
        let text = "url,username,password\nhttps://a.example,u,ok\nhttps://b.example,u,refused\n";
        assert!(import_csv(&mut conn, &Refuses, text).is_err());
        assert!(store::list(&conn).unwrap().is_empty());
    }

    #[test]
    fn header_with_unclosed_quote_reports_skip_without_writing() {
        let mut conn = db();
        let vault = MemoryVault::new();
        let report = import_csv(
            &mut conn,
            &vault,
            "\"url,username,password\nhttps://a.example,u,p",
        )
        .unwrap();
        assert_eq!(report.imported, 0);
        assert_eq!(
            report.skipped,
            vec![Skip {
                line: 1,
                reason: SkipReason::UnclosedQuote
            }]
        );
        assert!(store::list(&conn).unwrap().is_empty());
    }

    #[test]
    fn cr_only_unicode_default_port_and_extra_columns_behave_consistently() {
        let mut conn = db();
        let vault = MemoryVault::new();
        let text = "\u{feff}url,username,password,extra\r\
            https://EXAMPLE.com:443/login,,\"пароль\r\nс\rпереносом\",ignored\r\
            https://example.com/other,,duplicate-pw,extra2\r";
        let report = import_csv(&mut conn, &vault, text).unwrap();
        assert_eq!(report.imported, 1);
        assert_eq!(report.duplicates, 1);
        assert!(report.skipped.is_empty());
        let rows = stored(&conn, &vault);
        assert_eq!(
            rows,
            vec![(
                "https://example.com".into(),
                "".into(),
                "пароль\r\nс\rпереносом".into()
            )]
        );
    }

    #[test]
    fn imports_five_thousand_passwords_with_duplicates_and_skips() {
        let mut conn = db();
        let vault = Scramble;
        let mut text = String::from("Login_URI,LOGIN_USERNAME,LOGIN_PASSWORD,note\n");
        for i in 0..5_000 {
            match i % 25 {
                0 => {
                    let _ = writeln!(text, "ftp://bad{i}.example,u{i},pw{i},skip");
                }
                1 => {
                    let _ = writeln!(text, "https://dup.example,same,pw{i},dup");
                }
                _ => {
                    let _ = writeln!(text, "https://site{i}.example:8443/login,u{i},pw{i},ok");
                }
            }
        }
        let report = import_csv(&mut conn, &vault, &text).unwrap();
        // 5000 / 25 = 200 skipped (ftp), 200 dup rows (1 imported + 199 duplicates), 4600 unique.
        assert_eq!(report.skipped.len(), 200);
        assert_eq!(report.imported, 4_601);
        assert_eq!(report.duplicates, 199);
        assert_eq!(report.not_read, 0);
        let page = store::search(&conn, "site4999", 5).unwrap();
        assert_eq!(page.total, 4_601);
        assert_eq!(page.matched, 1);
        assert_eq!(page.passwords[0].site, "https://site4999.example:8443");
    }
}
