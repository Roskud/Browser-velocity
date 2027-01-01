//! Saved passwords: the passwords of a browser's export, kept in the profile
//! and looked up again on the Settings page - search, reveal one at a time,
//! copy, delete.
//!
//! A page is filled with a saved password only when the user picks the
//! account in the bar the browser shows for that page's site
//! ([`assist`]); a password the user signs in with is saved only when they
//! say so in the bar that offers it. There is no sync; an export is written only when the user asks for it. In the database a
//! password is stored as the blob the OS vault returned (DPAPI on Windows),
//! never as plaintext.
//!
//! * [`assist`] - the page script that finds sign-in forms and fills them,
//!   and which saved passwords a page may be filled with.
//! * [`csv`] - reads CSV text as the browsers write their exports.
//! * [`export`] - writes them out as CSV, in the columns browsers read.
//! * [`import`] - turns the rows of an export into saved passwords.
//! * [`store`] - the table, and the reads and deletions the page asks for.
//! * [`commands`] - the IPC commands, for the Settings page only.

pub mod assist;
pub mod csv;
pub mod export;
pub mod import;
pub mod store;

#[cfg(shell)]
pub mod commands;

pub use import::{import_csv, normalize_site, ImportReport, Skip, SkipReason};
pub use store::{
    add_if_new, compare, delete, delete_all, exists, for_sites, list, reveal, save, update,
    SaveOutcome, SavedPassword,
};

/// The largest export accepted, in bytes: what one IPC message can carry
/// (`security::ipc::MAX_MESSAGE_BYTES`). A bigger one is refused whole, not cut.
pub const MAX_FILE_BYTES: usize = 2 * 1024 * 1024;
/// Data rows read from one export. The rows after them are counted in
/// [`ImportReport::not_read`] and not stored.
pub const MAX_ROWS: usize = 20_000;

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("the file is larger than 2 MB")]
    TooLarge,
    #[error("the file has no header row")]
    NoHeader,
    #[error("the saved password was not found")]
    NotFound,
    #[error("the saved password cannot be read on this device or by this user; import it again")]
    Unreadable,
    #[error("the operating system refused to protect the password: {0}")]
    Protect(String),
    #[error("a password for this site and user name is already saved")]
    Duplicate,
    #[error("the user name is not one line of text")]
    BadUsername,
    #[error("the site is not a web address")]
    BadSite,
    #[error("the password is empty")]
    EmptyPassword,
    #[error("database error: {0}")]
    Database(#[from] rusqlite::Error),
}

impl Error {
    /// The stable code the page words (see `error.<code>` in the dictionaries).
    pub fn code(&self) -> &'static str {
        match self {
            Error::TooLarge => "too_large",
            Error::NoHeader => "no_header",
            Error::NotFound => "not_found",
            Error::Unreadable => "password_unreadable",
            Error::Protect(_) => "internal",
            Error::Duplicate => "password_exists",
            Error::BadSite => "bad_site",
            Error::BadUsername => "login_invalid",
            Error::EmptyPassword => "empty_password",
            Error::Database(_) => "storage",
        }
    }
}

/// The site as the user typed it, as saved passwords name it: an address
/// without a scheme is an https one, and a path is dropped.
pub fn typed_site(raw: &str) -> Result<String> {
    let raw = raw.trim();
    let with_scheme = if raw.contains("://") {
        raw.to_string()
    } else {
        format!("https://{raw}")
    };
    normalize_site(&with_scheme).map_err(|_| Error::BadSite)
}

/// A user name as typed: trimmed, one line, not a novel.
pub fn typed_username(raw: &str) -> Result<String> {
    let name = raw.trim();
    if name.chars().count() > 256 || name.chars().any(char::is_control) {
        return Err(Error::BadUsername);
    }
    Ok(name.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_typed_site_gets_https_and_loses_its_path() {
        assert_eq!(
            typed_site(" example.com/login ").unwrap(),
            "https://example.com"
        );
        assert_eq!(
            typed_site("http://Example.com:81/x").unwrap(),
            "http://example.com:81"
        );
        assert!(typed_site("").is_err());
        assert!(typed_site("ftp://example.com").is_err());
        assert!(typed_username("a\nb").is_err());
        assert_eq!(typed_username("  bob ").unwrap(), "bob");
    }

    #[test]
    fn an_export_may_be_as_large_as_one_message_carries() {
        assert_eq!(MAX_FILE_BYTES, 2 * 1024 * 1024);
        assert_eq!(MAX_FILE_BYTES, crate::security::ipc::MAX_MESSAGE_BYTES);
    }
}
