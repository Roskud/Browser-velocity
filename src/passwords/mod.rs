//! Saved passwords: the passwords of a browser's export, kept in the profile
//! and looked up again on the Settings page - search, reveal one at a time,
//! copy, delete.
//!
//! A page is filled with a saved password only when the user picks the
//! account in the bar the browser shows for that page's site
//! ([`assist`]); a password the user signs in with is saved only when they
//! say so in the bar that offers it. There is no sync. In the database a
//! password is stored as the blob the OS vault returned (DPAPI on Windows),
//! never as plaintext.
//!
//! * [`assist`] - the page script that finds sign-in forms and fills them,
//!   and which saved passwords a page may be filled with.
//! * [`csv`] - reads CSV text as the browsers write their exports.
//! * [`import`] - turns the rows of an export into saved passwords.
//! * [`store`] - the table, and the reads and deletions the page asks for.
//! * [`commands`] - the IPC commands, for the Settings page only.

pub mod assist;
pub mod csv;
pub mod import;
pub mod store;

#[cfg(shell)]
pub mod commands;

pub use import::{import_csv, normalize_site, ImportReport, Skip, SkipReason};
pub use store::{
    add_if_new, compare, delete, delete_all, for_sites, list, reveal, save, update, SaveOutcome,
    SavedPassword,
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
            Error::Duplicate => "duplicate",
            Error::BadSite => "bad_site",
            Error::EmptyPassword => "empty_password",
            Error::Database(_) => "storage",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_export_may_be_as_large_as_one_message_carries() {
        assert_eq!(MAX_FILE_BYTES, 2 * 1024 * 1024);
        assert_eq!(MAX_FILE_BYTES, crate::security::ipc::MAX_MESSAGE_BYTES);
    }
}
