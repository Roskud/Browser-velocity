//! Taking over bookmarks and history from another browser on this computer.
//!
//! The sources are the Chromium family (Chrome, Edge, Yandex Browser, Brave,
//! Vivaldi, Chromium, Opera, Opera GX) and Firefox:
//!
//! * [`discover`] finds their profiles under the directories it is given;
//! * [`gather`] reads one profile into memory, and [`write`] puts what was
//!   read into Velocity's own database ([`run_import`] does both):
//!   - what the other browser has on its bookmarks bar goes onto Velocity's
//!     bookmarks bar if that is empty, and everything else into a folder
//!     "Imported from ..." under "Other bookmarks"; if the bar has bookmarks
//!     already, everything goes into that folder, at the end of the bar;
//!   - a bookmark whose address is bookmarked in Velocity already is left
//!     out, so importing the same profile again adds only what is new;
//!   - history is merged into the history.
//!
//! **Only read, never written.** Nothing in the other browser's directories
//! is created, changed, locked or deleted. Its databases may be open in that
//! browser right now, so a database is first copied into a directory of
//! Velocity's own, the copy is read, and the copy is removed again whatever
//! happens (see [`files`]).
//!
//! **Not taken over: saved passwords.** The other browser keeps them
//! encrypted for itself (Chromium binds the key to the application, Firefox
//! keeps it in a key database of its own), and Velocity has no password
//! store to put them into. The files that hold them are not among the few
//! names this module ever opens - not even to count what is there. Open
//! tabs and settings are not taken over either. Cookies are, at the user's
//! request (see [`cookies`]).
//!
//! **Extensions are installed again, not copied** ([`extensions`]): the
//! profile's preference files say which there are and which store each came
//! from; the page of extensions fetches those of the Chrome Web Store and
//! Edge Add-ons from their store and has the user review them, as any other
//! install. Their settings and data stay behind. Firefox's are not taken
//! over.
//!
//! **Whatever the files contain.** They are someone else's format and may be
//! damaged: sizes, counts and nesting are capped, a file that makes no sense
//! ends in an [`ImportError`], and an entry that cannot be used is left out
//! and counted.

mod chromium;
#[cfg(shell)]
pub mod commands;
mod cookies;
mod discover;
pub mod extensions;
mod files;
mod firefox;
mod mozlz4;
mod pages;
mod sessions;
#[doc(hidden)]
pub mod testkit;
#[cfg(test)]
mod tests;

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
};

use rusqlite::Connection;
use serde::Serialize;

#[cfg(shell)]
pub(crate) use cookies::parse_import_file as parse_cookie_import_file;
pub use cookies::{Cookie, CookieSet, SameSite};
pub use discover::{discover, Roots};
pub use files::{remove_leftover_copies, scratch_dir};
pub use pages::{chromium_time_to_unix_ms, firefox_time_to_unix_ms};
#[cfg(shell)]
pub(crate) use sessions::chromium_tabs;

use crate::{
    bookmarks::{self, BookmarkError, NewBookmark},
    history::{self, ImportedPage},
    storage::{self, now_ms},
};

/// Most bookmarks and folders taken from one profile.
pub const MAX_BOOKMARK_ITEMS: usize = 50_000;
/// Deepest level of Velocity's bookmark tree an imported item is put at (the
/// two roots are level 0). The bookmarks page does not show anything deeper.
pub const MAX_BOOKMARK_DEPTH: usize = 64;
/// Most addresses taken from one profile's history: the most recently
/// visited ones.
pub const HISTORY_LIMIT: usize = 20_000;

/// Level of the folders that stand for the other browser's own roots
/// ("Bookmarks bar", "Other bookmarks", ...) where they are deepest: below
/// the folder the import creates, which is below one of Velocity's roots.
const SOURCE_ROOT_DEPTH: usize = 2;
/// Longest title kept, in characters - what [`bookmarks::add`] keeps.
const MAX_TITLE_CHARS: usize = 512;
/// Longest profile name shown and used in the folder title, in characters.
const MAX_LABEL_CHARS: usize = 60;

/// How a browser keeps its data, which decides how it is read.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Family {
    Chromium,
    Firefox,
}

/// A profile of another browser that data can be taken from.
#[derive(Clone, Debug, PartialEq)]
pub struct Source {
    pub family: Family,
    /// The browser's name as it is listed ("Google Chrome").
    pub browser: &'static str,
    /// The short name used in the title of the bookmark folder ("Chrome").
    pub short: &'static str,
    /// The profile's name: the one the browser shows, or the name of its
    /// directory.
    pub profile: String,
    /// The only profile of this browser that was found: its name then says
    /// nothing the browser's name does not.
    pub sole: bool,
    /// The profile's directory.
    pub dir: PathBuf,
    /// The file the bookmarks are read from, if the profile has one.
    pub bookmarks: Option<PathBuf>,
    /// The profile has bookmarks only in a form its browser encrypts for
    /// itself: they cannot be read, and the user is told so.
    pub bookmarks_encrypted: bool,
    /// The database the history is read from, if the profile has one.
    pub history: Option<PathBuf>,
    /// The database the cookies (the sites the user is signed in to) are
    /// read from, if the profile has one.
    pub cookies: Option<PathBuf>,
    /// The browser encrypts its cookies with a key only it can use: little
    /// or nothing of them can be imported, and the user is told before.
    pub cookies_app_bound: bool,
    /// When the profile was last used, in seconds since 1970 (0: unknown):
    /// the one used last is offered first.
    pub last_used: f64,
    /// The browser's `Local State`, which holds the key its cookies are
    /// encrypted with (the Chromium family).
    pub local_state: Option<PathBuf>,
    /// The files the profile records its extensions in, the one whose word
    /// counts first (`Secure Preferences`, `Preferences`; the Chromium
    /// family). Empty: there are none to take over.
    pub preferences: Vec<PathBuf>,
    /// The file the browser saves its open tabs in, if the profile has one
    /// (Firefox's last session).
    pub session: Option<PathBuf>,
}

/// The language the names the import makes up are in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Language {
    English,
    Russian,
}

impl Language {
    /// From the UI language code ("en" / "ru").
    pub fn from_code(code: &str) -> Language {
        if code == "ru" {
            Language::Russian
        } else {
            Language::English
        }
    }
}

/// A browser's name as it is shown in `language`. One of them is known
/// under a name of its own in Russian.
pub fn browser_name(browser: &'static str, language: Language) -> &'static str {
    match (browser, language) {
        ("Yandex Browser", Language::Russian) => "Яндекс Браузер",
        (name, _) => name,
    }
}

/// Title of the folder a profile's bookmarks are put into: a fixed pattern
/// around the browser's name and, where the browser has several profiles,
/// the profile's.
pub fn folder_title(language: Language, browser: &str, profile: Option<&str>) -> String {
    let from = match language {
        Language::English => format!("Imported from {browser}"),
        Language::Russian => format!("Импортировано из {browser}"),
    };
    match profile {
        Some(profile) if !profile.is_empty() => format!("{from} — {profile}"),
        _ => from,
    }
}

/// The folders every browser has under one name or another.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum KnownFolder {
    Bar,
    Menu,
    Other,
    Mobile,
}

impl KnownFolder {
    pub(crate) fn name(self, language: Language) -> &'static str {
        match (self, language) {
            (KnownFolder::Bar, Language::English) => "Bookmarks bar",
            (KnownFolder::Bar, Language::Russian) => "Панель закладок",
            (KnownFolder::Menu, Language::English) => "Bookmarks menu",
            (KnownFolder::Menu, Language::Russian) => "Меню закладок",
            (KnownFolder::Other, Language::English) => "Other bookmarks",
            (KnownFolder::Other, Language::Russian) => "Другие закладки",
            (KnownFolder::Mobile, Language::English) => "Mobile bookmarks",
            (KnownFolder::Mobile, Language::Russian) => "Мобильные закладки",
        }
    }
}

/// What to take.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Options {
    pub bookmarks: bool,
    pub history: bool,
    pub cookies: bool,
    /// The tabs that were open in the other browser at its last save: they
    /// go into a bookmarks folder of their own.
    pub tabs: bool,
}

/// One of the kinds of data.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    Bookmarks,
    History,
    Cookies,
    /// Which extensions there are (read on its own, see [`extensions`]).
    Extensions,
    /// The tabs open in the last session (see [`sessions`]).
    Tabs,
}

impl Part {
    const fn word(self) -> &'static str {
        match self {
            Part::Bookmarks => "bookmarks",
            Part::History => "history",
            Part::Cookies => "cookies",
            Part::Extensions => "extensions",
            Part::Tabs => "tabs",
        }
    }
}

impl std::fmt::Display for Part {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.word())
    }
}

/// Why a part of an import did not happen; when every part chosen failed,
/// why the import did not. Each part is read and written on its own: one
/// that fails does not hold back the others, and what fails leaves
/// Velocity's bookmarks and history as they were.
#[derive(Debug, thiserror::Error)]
pub enum ImportError {
    #[error("nothing was chosen to import")]
    NothingChosen,
    #[error("this profile has no {0} to import")]
    Missing(Part),
    #[error("the other browser's {0} file could not be read ({1})")]
    Unreadable(Part, std::io::ErrorKind),
    #[error(
        "the other browser keeps its {0} file locked: it is running, perhaps in the background"
    )]
    Locked(Part),
    #[error("Velocity could not make its copy of the other browser's file ({0})")]
    Scratch(std::io::ErrorKind),
    #[error("the other browser's {0} file is larger than an import takes")]
    TooLarge(Part),
    #[error("the other browser's {0} file is damaged or in a format this version does not know")]
    Malformed(Part),
    #[error(transparent)]
    Storage(#[from] storage::Error),
}

impl ImportError {
    /// A stable name of the failure for the UI, which has the words for it.
    pub fn code(&self) -> &'static str {
        match self {
            ImportError::NothingChosen => "migration_nothing_chosen",
            ImportError::Missing(Part::Bookmarks) => "migration_bookmarks_missing",
            ImportError::Missing(Part::History) => "migration_history_missing",
            ImportError::Missing(Part::Cookies) => "migration_cookies_missing",
            ImportError::Missing(Part::Extensions) => "migration_extensions_missing",
            ImportError::Missing(Part::Tabs) => "migration_tabs_missing",
            ImportError::Unreadable(Part::Bookmarks, _) => "migration_bookmarks_unreadable",
            ImportError::Unreadable(Part::History, _) => "migration_history_unreadable",
            ImportError::Unreadable(Part::Cookies, _) => "migration_cookies_unreadable",
            ImportError::Unreadable(Part::Extensions, _) => "migration_extensions_unreadable",
            ImportError::Unreadable(Part::Tabs, _) => "migration_tabs_unreadable",
            ImportError::Locked(Part::Bookmarks) => "migration_bookmarks_locked",
            ImportError::Locked(Part::History) => "migration_history_locked",
            ImportError::Locked(Part::Cookies) => "migration_cookies_locked",
            ImportError::Locked(Part::Extensions) => "migration_extensions_locked",
            ImportError::Locked(Part::Tabs) => "migration_tabs_locked",
            ImportError::Scratch(_) => "migration_scratch",
            ImportError::TooLarge(Part::Bookmarks) => "migration_bookmarks_too_large",
            ImportError::TooLarge(Part::History) => "migration_history_too_large",
            ImportError::TooLarge(Part::Cookies) => "migration_cookies_too_large",
            ImportError::TooLarge(Part::Extensions) => "migration_extensions_too_large",
            ImportError::TooLarge(Part::Tabs) => "migration_tabs_too_large",
            ImportError::Malformed(Part::Bookmarks) => "migration_bookmarks_malformed",
            ImportError::Malformed(Part::History) => "migration_history_malformed",
            ImportError::Malformed(Part::Cookies) => "migration_cookies_malformed",
            ImportError::Malformed(Part::Extensions) => "migration_extensions_malformed",
            ImportError::Malformed(Part::Tabs) => "migration_tabs_malformed",
            ImportError::Storage(_) => "storage",
        }
    }
}

impl From<rusqlite::Error> for ImportError {
    fn from(err: rusqlite::Error) -> Self {
        ImportError::Storage(err.into())
    }
}

impl From<BookmarkError> for ImportError {
    fn from(err: BookmarkError) -> Self {
        match err {
            BookmarkError::Storage(err) => ImportError::Storage(err),
            other => ImportError::Storage(storage::Error::Invalid(other.to_string())),
        }
    }
}

/// What an import did.
#[derive(Serialize, Clone, Debug, Default, PartialEq, Eq)]
pub struct Report {
    pub browser: String,
    pub profile: String,
    /// Present if bookmarks were asked for.
    pub bookmarks: Option<BookmarkReport>,
    /// Present if history was asked for.
    pub history: Option<HistoryReport>,
    /// Present if cookies were asked for. Filled in once the web engine has
    /// taken them (see [`CookieReport`]).
    pub cookies: Option<CookieReport>,
    /// Present if the open tabs were asked for.
    pub tabs: Option<TabReport>,
}

/// What came of the open tabs: they are written as a bookmarks folder of
/// their own, and counted as bookmarks are.
#[derive(Serialize, Clone, Debug, Default, PartialEq, Eq)]
pub struct TabReport {
    /// Tabs put into the folder.
    pub imported: usize,
    /// Tabs whose address is bookmarked already, so they are not put in
    /// again.
    pub already_present: usize,
    /// Tabs left out: private, of a container, not a web address, or
    /// without a page.
    pub skipped: usize,
    /// The session had more tabs than the import takes.
    pub truncated: bool,
    /// The folder the tabs went into, by its name.
    pub folder: Option<String>,
    /// Why no tabs were imported, as a code the page has words for.
    pub error: Option<String>,
}

/// What came of the cookies: they go into the web engine's own store, not
/// into Velocity's database, and are counted here.
#[derive(Serialize, Clone, Debug, Default, PartialEq, Eq)]
pub struct CookieReport {
    /// Total cookie entries examined in the source.
    pub total: usize,
    /// Cookies the engine took.
    pub imported: usize,
    /// Cookies skipped because an identical cookie was already present (either
    /// earlier in the import source or already in Velocity's cookie store).
    pub duplicates: usize,
    /// Cookies the other browser encrypts so that only it can read them
    /// (app-bound encryption of Chrome 127 and later).
    pub app_bound: usize,
    /// Cookies that did not decrypt.
    pub unreadable: usize,
    /// Cookies left out (expired, of a container or partitioned, too large,
    /// damaged) or refused by the engine.
    pub skipped: usize,
    /// Subset of `skipped` left out because the cookie was already expired.
    pub expired: usize,
    /// Subset of `skipped` left out because the cookie was container- or
    /// site-partitioned (Firefox containers / Chromium CHIPS).
    pub partitioned: usize,
    /// Subset of `skipped` left out because the row or attributes were
    /// malformed or unsupported (e.g. non-UTF-8, oversized, `localhost`, bad
    /// `__Host-` prefix, or refused by the engine).
    pub malformed: usize,
    /// The profile had more than the import takes; the rest was left.
    pub truncated: bool,
    /// Why no cookies were read at all, as a code the page has words for
    /// ("migration_cookies_unreadable": the browser keeps its file locked
    /// while it runs). The rest of the import is not held back by it.
    pub error: Option<String>,
    /// The engine cannot take cookies here (not Windows).
    pub unsupported: bool,
}

#[derive(Serialize, Clone, Debug, Default, PartialEq, Eq)]
pub struct BookmarkReport {
    /// Bookmarks created.
    pub imported: usize,
    /// Of them, those put straight onto the bookmarks bar (with what is in
    /// the folders that were on the other browser's bar).
    pub on_bar: usize,
    /// Folders created, not counting the import's own folder.
    pub folders: usize,
    /// Bookmarks left out because their address is bookmarked already.
    pub already_present: usize,
    /// Bookmarks left out: not a kind of address Velocity bookmarks, or
    /// nested deeper than the bookmark tree goes.
    pub skipped: usize,
    /// The profile had more than [`MAX_BOOKMARK_ITEMS`]; the rest was left.
    pub truncated: bool,
    /// Why the bookmarks were not imported, as a code the page has words
    /// for. The other parts are not held back by it.
    pub error: Option<String>,
    /// The folder "Imported from ..." that was created, if one was needed:
    /// no empty folder is left behind.
    pub folder_id: Option<i64>,
    pub folder: Option<String>,
    /// That folder is on the bookmarks bar (otherwise it is under "Other
    /// bookmarks").
    pub folder_on_bar: bool,
}

#[derive(Serialize, Clone, Debug, Default, PartialEq, Eq)]
pub struct HistoryReport {
    /// Addresses the history did not have.
    pub imported: usize,
    /// Addresses the history had already; their counts were merged.
    pub already_present: usize,
    /// Entries left out because they are not web pages.
    pub skipped: usize,
    /// The profile had more than `limit` addresses; the older ones were
    /// left.
    pub truncated: bool,
    pub limit: usize,
    /// Why the history was not imported (see [`BookmarkReport::error`]).
    pub error: Option<String>,
}

/// A bookmark or a folder read from another browser: checked, clipped and
/// counted, ready to be written.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Item {
    Folder { title: String, children: Vec<Item> },
    Link { title: String, url: String },
}

/// The bookmarks of one profile.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct BookmarkSet {
    /// What the other browser shows on its bookmarks bar.
    pub bar: Vec<Item>,
    /// One folder per other root of that browser that has something in it.
    pub roots: Vec<Item>,
    pub skipped: usize,
    pub truncated: bool,
}

/// The history of one profile, newest first.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct HistorySet {
    pub pages: Vec<ImportedPage>,
    pub skipped: usize,
    pub truncated: bool,
}

/// A copy of another browser's database that could not be made sense of.
/// The reason is for the log; the user is told the file is damaged.
#[derive(Debug)]
pub(crate) struct Unusable(pub String);

impl From<rusqlite::Error> for Unusable {
    fn from(err: rusqlite::Error) -> Self {
        Unusable(err.to_string())
    }
}

/// Keeps count while the bookmarks of a profile are gathered: how many were
/// taken, how many were left out, and whether there is room for more.
#[derive(Debug, Default)]
pub(crate) struct Tally {
    taken: usize,
    links: usize,
    pub skipped: usize,
    pub truncated: bool,
}

impl Tally {
    /// Room for one more bookmark or folder? From the first "no" on, the
    /// set is marked as cut short and nothing more is taken or counted.
    fn admit(&mut self) -> bool {
        if self.truncated || self.taken >= MAX_BOOKMARK_ITEMS {
            self.truncated = true;
            return false;
        }
        self.taken += 1;
        true
    }

    /// A bookmark with this title and address, if it is one Velocity keeps.
    pub fn link(&mut self, title: &str, url: &str) -> Option<Item> {
        if self.truncated {
            return None;
        }
        if !bookmarks::is_allowed_url(url) {
            self.skipped += 1;
            return None;
        }
        if !self.admit() {
            return None;
        }
        self.links += 1;
        let title = clip(title, MAX_TITLE_CHARS);
        Some(Item::Link {
            // A bookmark without a name is shown by its address, as the
            // import of a bookmark file does it.
            title: if title.is_empty() {
                url.to_string()
            } else {
                title
            },
            url: url.to_string(),
        })
    }

    /// Counts a folder that is about to be taken. False if there is no room.
    pub fn folder(&mut self) -> bool {
        self.admit()
    }

    /// The finished set. Folders alone are not worth importing: without a
    /// single bookmark the set is empty.
    pub fn finish(self, bar: Vec<Item>, roots: Vec<Item>) -> BookmarkSet {
        let any = self.links > 0;
        BookmarkSet {
            bar: if any { bar } else { Vec::new() },
            roots: if any { roots } else { Vec::new() },
            skipped: self.skipped,
            truncated: self.truncated,
        }
    }
}

/// The first `max` characters of `text`.
pub(crate) fn clip(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

/// A name from another browser's files made fit to be shown and to be part
/// of a folder title: on one line, without control characters, not too long.
/// (It is still only ever shown as text.)
pub(crate) fn clean_label(text: &str) -> String {
    let mut out = String::with_capacity(text.len().min(MAX_LABEL_CHARS * 4));
    let mut count = 0usize;
    let mut pending_space = false;
    for ch in text.chars() {
        if ch.is_control() || ch.is_whitespace() {
            if count > 0 {
                pending_space = true;
            }
            continue;
        }
        if pending_space {
            if count >= MAX_LABEL_CHARS {
                break;
            }
            out.push(' ');
            count += 1;
            pending_space = false;
        }
        if count >= MAX_LABEL_CHARS {
            break;
        }
        out.push(ch);
        count += 1;
    }
    while out.ends_with(' ') {
        out.pop();
    }
    out
}

/// The name of a folder as it is kept: on one line, not too long, never
/// empty.
pub(crate) fn folder_name(name: &str) -> String {
    let mut title = String::with_capacity(name.len().min(MAX_TITLE_CHARS * 4));
    let mut count = 0usize;
    let mut started = false;
    for ch in name.chars() {
        let ch = if ch.is_control() { ' ' } else { ch };
        if !started {
            if ch.is_whitespace() {
                continue;
            }
            started = true;
        }
        if count >= MAX_TITLE_CHARS {
            break;
        }
        title.push(ch);
        count += 1;
    }
    while title.ends_with(char::is_whitespace) {
        title.pop();
    }
    if title.is_empty() {
        "—".to_string()
    } else {
        title
    }
}

/// Is `name` a table of the database behind `conn`? A view of that name
/// could run anything its author put into it, and is not read.
pub(crate) fn require_table(conn: &Connection, name: &str) -> Result<(), Unusable> {
    let mut stmt = conn.prepare_cached("SELECT type FROM sqlite_master WHERE name = ?1")?;
    let mut rows = stmt.query([name])?;
    let Some(row) = rows.next()? else {
        return Err(Unusable(format!("there is no table '{name}'")));
    };
    match row.get_ref(0)?.as_str() {
        Ok("table") => Ok(()),
        Ok(other) => Err(Unusable(format!("'{name}' is a {other}, not a table"))),
        Err(_) => Err(Unusable(format!("'{name}' has an unreadable type"))),
    }
}

/// The sources the latest search found, each under an id of the host's own
/// making. The page that lists them sends such an id back to say which one
/// it means: no path crosses the bridge in either direction, and an id that
/// is not in the latest list means nothing.
#[derive(Debug, Default)]
pub struct SourceRegistry {
    /// Every id given out in this run, by profile directory. A profile
    /// keeps its id from one search to the next, so a list that is still on
    /// screen in another tab goes on meaning the same profiles.
    ids: HashMap<(Family, PathBuf), String>,
    listed: Vec<(String, Source)>,
    /// The extensions read from listed profiles, and those handed over to
    /// the page of extensions.
    pub extensions: extensions::ExtensionChoices,
}

impl SourceRegistry {
    /// Replaces the list with what a search found and returns it with ids.
    pub fn replace(&mut self, found: Vec<Source>) -> &[(String, Source)] {
        let mut listed: Vec<(String, Source)> = Vec::with_capacity(found.len());
        let mut seen: HashSet<String> = HashSet::with_capacity(found.len());
        for source in found {
            let key = (source.family, source.dir.clone());
            let id = match self.ids.get(&key) {
                Some(id) => id.clone(),
                None => {
                    let id = self.new_id();
                    self.ids.insert(key, id.clone());
                    id
                }
            };
            // The same directory twice in one search is one source.
            if seen.insert(id.clone()) {
                listed.push((id, source));
            }
        }
        self.listed = listed;
        // What was read from a profile that is gone means nothing now.
        let ids: HashSet<&str> = self.listed.iter().map(|(id, _)| id.as_str()).collect();
        self.extensions.retain_sources(&ids);
        &self.listed
    }

    /// The listed sources with their ids.
    pub fn listed(&self) -> &[(String, Source)] {
        &self.listed
    }

    /// The source the latest list has under `id`.
    pub fn get(&self, id: &str) -> Option<&Source> {
        self.listed
            .iter()
            .find(|(listed_id, _)| listed_id == id)
            .map(|(_, source)| source)
    }

    /// An id that says nothing about the profile it stands for.
    fn new_id(&self) -> String {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let taken = |id: &str| self.ids.values().any(|used| used == id);
        let mut attempt = 0u64;
        let mut id = String::with_capacity(16);
        loop {
            let mut bytes = [0u8; 8];
            if getrandom::fill(&mut bytes).is_err() {
                // No randomness to be had: any number not used yet will do.
                // An id is not a secret; it only must not be a path.
                bytes = (self.ids.len() as u64 + attempt).to_le_bytes();
            }
            attempt += 1;
            id.clear();
            for &byte in &bytes {
                id.push(HEX[(byte >> 4) as usize] as char);
                id.push(HEX[(byte & 0x0f) as usize] as char);
            }
            if !taken(&id) {
                return id;
            }
        }
    }
}

/// What [`gather`] read from another browser: everything an import needs,
/// in memory. That browser's files are not needed any more.
#[derive(Debug)]
pub struct Gathered {
    browser: &'static str,
    short: &'static str,
    profile: String,
    sole: bool,
    /// Each part asked for, or why it was not read: one part does not hold
    /// back another.
    marks: Option<Result<BookmarkSet, ImportError>>,
    pages: Option<Result<HistorySet, ImportError>>,
    cookies: Option<Result<CookieSet, ImportError>>,
    tabs: Option<Result<sessions::TabSet, ImportError>>,
}

impl Gathered {
    /// Takes the cookies out, for the web engine: they are not written to
    /// Velocity's database with the rest.
    pub fn take_cookies(&mut self) -> Option<Result<CookieSet, ImportError>> {
        self.cookies.take()
    }
}

/// Reads what `options` asks for from `source`.
///
/// `own_dir` is a directory of Velocity's own (the profile directory): the
/// copy of the other browser's database is made in a sub-directory of it and
/// removed again before this returns, also when it fails. Nothing of
/// Velocity's is changed; this can run on any thread.
pub fn gather(
    source: &Source,
    options: Options,
    own_dir: &Path,
    language: Language,
) -> Result<Gathered, ImportError> {
    gather_with_progress(source, options, own_dir, language, &|_| {})
}

/// Like [`gather`], telling `progress` which part it starts reading:
/// `"bookmarks"`, `"history"`, `"cookies"` or `"tabs"`.
pub fn gather_with_progress(
    source: &Source,
    options: Options,
    own_dir: &Path,
    language: Language,
    progress: &dyn Fn(&'static str),
) -> Result<Gathered, ImportError> {
    if !options.bookmarks && !options.history && !options.cookies && !options.tabs {
        return Err(ImportError::NothingChosen);
    }
    // What a run that was cut short may have left.
    remove_leftover_copies(own_dir);
    if options.bookmarks || options.history {
        progress(if options.bookmarks {
            "bookmarks"
        } else {
            "history"
        });
    }
    let (marks, pages) = read_source(source, options, own_dir, language);
    let cookies = options.cookies.then(|| {
        progress("cookies");
        read_cookies(source, own_dir)
    });
    let tabs = options.tabs.then(|| {
        progress("tabs");
        sessions::read_tabs(source)
    });
    for (part, failed) in [
        (
            Part::Bookmarks,
            marks.as_ref().and_then(|read| read.as_ref().err()),
        ),
        (
            Part::History,
            pages.as_ref().and_then(|read| read.as_ref().err()),
        ),
        (
            Part::Cookies,
            cookies.as_ref().and_then(|read| read.as_ref().err()),
        ),
        (
            Part::Tabs,
            tabs.as_ref().and_then(|read| read.as_ref().err()),
        ),
    ] {
        if let Some(err) = failed {
            tracing::info!(%part, code = err.code(), %err, "a part of the import was not read");
        }
    }
    // Only when nothing at all could be read does the import fail as a
    // whole; otherwise the report says what failed, part by part.
    let all_failed = [
        marks.as_ref().map(Result::is_err),
        pages.as_ref().map(Result::is_err),
        cookies.as_ref().map(Result::is_err),
        tabs.as_ref().map(Result::is_err),
    ]
    .into_iter()
    .flatten()
    .all(|failed| failed);
    if all_failed {
        let first = marks
            .and_then(Result::err)
            .or_else(|| pages.and_then(Result::err))
            .or_else(|| cookies.and_then(Result::err))
            .or_else(|| tabs.and_then(Result::err));
        return Err(first.unwrap_or(ImportError::NothingChosen));
    }
    Ok(Gathered {
        browser: source.browser,
        short: source.short,
        profile: source.profile.clone(),
        sole: source.sole,
        marks,
        pages,
        cookies,
        tabs,
    })
}

/// Writes what was gathered into the profile database behind `conn`, in one
/// transaction: an import that fails leaves nothing behind.
pub fn write(
    conn: &mut Connection,
    gathered: Gathered,
    language: Language,
) -> Result<Report, ImportError> {
    let now = now_ms();
    let tx = conn.transaction()?;
    let bookmarks = match gathered.marks {
        Some(Ok(set)) => {
            let profile = (!gathered.sole).then_some(gathered.profile.as_str());
            let title = folder_title(language, gathered.short, profile);
            Some(write_bookmarks(&tx, &title, set, language)?)
        }
        Some(Err(err)) => Some(BookmarkReport {
            error: Some(err.code().to_string()),
            ..BookmarkReport::default()
        }),
        None => None,
    };
    let history = match gathered.pages {
        Some(Ok(set)) => Some(merge_history(&tx, set, now)?),
        Some(Err(err)) => Some(HistoryReport {
            error: Some(err.code().to_string()),
            limit: HISTORY_LIMIT,
            ..HistoryReport::default()
        }),
        None => None,
    };
    let tabs = match gathered.tabs {
        Some(Ok(set)) => {
            let profile = (!gathered.sole).then_some(gathered.profile.as_str());
            let title = tabs_folder_title(language, gathered.short, profile);
            Some(write_tabs(&tx, &title, set, language)?)
        }
        Some(Err(err)) => Some(TabReport {
            error: Some(err.code().to_string()),
            ..TabReport::default()
        }),
        None => None,
    };
    tx.commit()?;

    tracing::info!(
        browser = gathered.short,
        bookmarks = bookmarks.as_ref().map(|report| report.imported),
        history = history.as_ref().map(|report| report.imported),
        tabs = tabs.as_ref().map(|report| report.imported),
        "imported data from another browser"
    );
    Ok(Report {
        browser: browser_name(gathered.browser, language).to_string(),
        profile: gathered.profile,
        bookmarks,
        history,
        cookies: None,
        tabs,
    })
}

/// The title of the folder the open tabs of a profile go into.
fn tabs_folder_title(language: Language, browser: &str, profile: Option<&str>) -> String {
    let from = match language {
        Language::English => format!("Open tabs of the last session: {browser}"),
        Language::Russian => format!("Вкладки прошлой сессии: {browser}"),
    };
    match profile {
        Some(profile) if !profile.is_empty() => format!("{from} — {profile}"),
        _ => from,
    }
}

/// Writes the open tabs as a folder of their own, the way bookmarks are
/// written: nothing already bookmarked is put in again.
fn write_tabs(
    conn: &Connection,
    title: &str,
    set: sessions::TabSet,
    language: Language,
) -> Result<TabReport, ImportError> {
    if set.items.is_empty() {
        return Ok(TabReport {
            skipped: set.skipped,
            truncated: set.truncated,
            ..TabReport::default()
        });
    }
    let bookmarks = BookmarkSet {
        bar: Vec::new(),
        roots: set.items,
        skipped: set.skipped,
        truncated: set.truncated,
    };
    let report = write_bookmarks(conn, title, bookmarks, language)?;
    Ok(TabReport {
        imported: report.imported,
        already_present: report.already_present,
        skipped: report.skipped,
        truncated: report.truncated,
        folder: report.folder,
        error: None,
    })
}

/// Reads the cookies of `source` from a private copy of its database,
/// taking the copy again if it reads as damaged (ordinary page loads write
/// to a browser's cookie database constantly, so this is the part most
/// likely to be copied mid-write while that browser is still running). A
/// browser of the Chromium family keeps its database locked while it runs:
/// then this fails, and the user is asked to close it.
fn read_cookies(source: &Source, own_dir: &Path) -> Result<CookieSet, ImportError> {
    let Some(file) = &source.cookies else {
        return Err(ImportError::Missing(Part::Cookies));
    };
    let now = now_ms() / 1000;
    read_copy(file, own_dir, Part::Cookies, |conn| match source.family {
        Family::Firefox => cookies::read_firefox(conn, now),
        Family::Chromium => {
            let key = source
                .local_state
                .as_deref()
                .and_then(|path| files::read_limited(path, cookies::MAX_LOCAL_STATE_BYTES).ok())
                .and_then(|bytes| cookies::os_crypt_key(&bytes));
            cookies::read_chromium(conn, key.as_deref(), now)
        }
    })
}

/// The cookies of the profile a WebView2 user data folder holds - that of
/// the browser itself before it ran on its own engine - read from a copy
/// in `own_dir`, for the browser to keep its user signed in to sites when
/// it moves to its own engine. Expired and unusable ones are left out.
pub fn read_webview2_cookies(user_data: &Path, own_dir: &Path) -> Result<Vec<Cookie>, ImportError> {
    let engine = user_data.join("EBWebView");
    let profile = engine.join("Default");
    let file = [
        profile.join("Network").join("Cookies"),
        profile.join("Cookies"),
    ]
    .into_iter()
    .find(|file| std::fs::symlink_metadata(file).is_ok_and(|meta| meta.is_file()))
    .ok_or(ImportError::Missing(Part::Cookies))?;
    let key = files::read_limited(&engine.join("Local State"), cookies::MAX_LOCAL_STATE_BYTES)
        .ok()
        .and_then(|bytes| cookies::os_crypt_key(&bytes));
    let now = now_ms() / 1000;
    read_copy(&file, own_dir, Part::Cookies, |conn| {
        cookies::read_chromium(conn, key.as_deref(), now)
    })
    .map(|set| set.cookies)
}

/// [`gather`] and [`write`] in one go.
pub fn run_import(
    conn: &mut Connection,
    source: &Source,
    options: Options,
    own_dir: &Path,
    language: Language,
) -> Result<Report, ImportError> {
    let gathered = gather(source, options, own_dir, language)?;
    write(conn, gathered, language)
}

/// How many times a database copy that reads as damaged is taken again: the
/// other browser may have been writing while it was copied.
const READ_ATTEMPTS: u32 = 3;
const READ_PAUSE: std::time::Duration = std::time::Duration::from_millis(500);

/// Reads from a copy of the database at `file`, taking the copy again when
/// it reads as damaged.
fn read_copy<T>(
    file: &Path,
    own_dir: &Path,
    part: Part,
    read: impl Fn(&Connection) -> Result<T, Unusable>,
) -> Result<T, ImportError> {
    let mut attempt = 1;
    loop {
        let outcome = files::Snapshot::take(file, own_dir)
            .map_err(|err| err.for_part(part))
            .and_then(|copy| {
                read(copy.conn()).map_err(|err| {
                    tracing::debug!(reason = %err.0, %part, "another browser's database cannot be used");
                    ImportError::Malformed(part)
                })
            });
        match outcome {
            Err(ImportError::Malformed(_)) if attempt < READ_ATTEMPTS => {
                tracing::debug!(attempt, %part, "the copy read as damaged; copying again");
                attempt += 1;
                std::thread::sleep(READ_PAUSE);
            }
            outcome => return outcome,
        }
    }
}

/// Everything the import wants from the other browser, read into memory,
/// part by part: each part asked for, or why it could not be read. When
/// this returns, that browser's files are not needed any more and the
/// copies of its databases are gone.
#[allow(clippy::type_complexity)]
fn read_source(
    source: &Source,
    options: Options,
    own_dir: &Path,
    language: Language,
) -> (
    Option<Result<BookmarkSet, ImportError>>,
    Option<Result<HistorySet, ImportError>>,
) {
    let wanted = |file: &Option<PathBuf>, wanted: bool, part: Part| {
        wanted.then(|| file.clone().ok_or(ImportError::Missing(part)))
    };
    let bookmarks_file = wanted(&source.bookmarks, options.bookmarks, Part::Bookmarks);
    let history_file = wanted(&source.history, options.history, Part::History);
    match source.family {
        Family::Chromium => {
            let marks = bookmarks_file
                .map(|file| file.and_then(|file| chromium::read_bookmarks(&file, language)));
            let pages = history_file.map(|file| {
                file.and_then(|file| {
                    read_copy(&file, own_dir, Part::History, chromium::read_history)
                })
            });
            (marks, pages)
        }
        Family::Firefox => {
            // Bookmarks and history are in the same database, and each part
            // reads a copy of its own: a bookmark tree that cannot be read
            // does not hold back the history, and the other way round, and
            // each read has its own time limit.
            let marks = bookmarks_file.map(|file| {
                file.and_then(|file| {
                    read_copy(&file, own_dir, Part::Bookmarks, |conn| {
                        firefox::read_bookmarks(conn, language)
                    })
                })
            });
            let pages = history_file.map(|file| {
                file.and_then(|file| {
                    read_copy(&file, own_dir, Part::History, firefox::read_history)
                })
            });
            (marks, pages)
        }
    }
}

/// Puts the bookmarks of a profile into Velocity's tree.
fn write_bookmarks(
    conn: &Connection,
    title: &str,
    set: BookmarkSet,
    language: Language,
) -> Result<BookmarkReport, ImportError> {
    let mut report = BookmarkReport {
        skipped: set.skipped,
        truncated: set.truncated,
        ..BookmarkReport::default()
    };
    // What is bookmarked already is not bookmarked again. Only what was
    // there before counts: the same address twice in the other browser is
    // that user's own arrangement and is kept.
    let known = bookmarks::all_urls(conn)?;
    let bar = without_known(set.bar, &known, &mut report.already_present);
    let roots = without_known(set.roots, &known, &mut report.already_present);
    if bar.is_empty() && roots.is_empty() {
        return Ok(report);
    }
    let bar_is_free = bookmarks::children(conn, bookmarks::BAR_ID)?.is_empty();
    // What goes into the import's own folder.
    let mut rest = Vec::new();
    if bar_is_free {
        // The other browser's bar becomes this one's.
        write_items(conn, bookmarks::BAR_ID, &bar, &mut report)?;
        report.on_bar = report.imported;
    } else if !bar.is_empty() {
        rest.push(Item::Folder {
            title: KnownFolder::Bar.name(language).to_string(),
            children: bar,
        });
    }
    rest.extend(roots);
    // One root alone needs no folder of its own inside the import's. Only a
    // folder is unwrapped: a single bookmark is kept as it is.
    if matches!(rest.as_slice(), [Item::Folder { .. }]) {
        if let Some(Item::Folder { children, .. }) = rest.pop() {
            rest = children;
        }
    }
    if rest.is_empty() {
        return Ok(report);
    }
    // Beside what is on the bar already, or out of the way of a bar that
    // has just been filled.
    let parent = if bar_is_free {
        bookmarks::OTHER_ID
    } else {
        bookmarks::BAR_ID
    };
    let folder = bookmarks::add(conn, parent, title, None, None)?;
    write_items(conn, folder, &rest, &mut report)?;
    report.folder_id = Some(folder);
    report.folder = Some(title.to_string());
    report.folder_on_bar = !bar_is_free;
    Ok(report)
}

/// `items` without the bookmarks whose address is in `known` and without
/// the folders that are left empty by that. `dropped` counts the bookmarks
/// left out.
fn without_known(items: Vec<Item>, known: &HashSet<String>, dropped: &mut usize) -> Vec<Item> {
    items
        .into_iter()
        .filter_map(|item| match item {
            Item::Link { ref url, .. } if known.contains(url) => {
                *dropped += 1;
                None
            }
            link @ Item::Link { .. } => Some(link),
            Item::Folder { title, children } => {
                let children = without_known(children, known, dropped);
                (!children.is_empty()).then_some(Item::Folder { title, children })
            }
        })
        .collect()
}

/// Appends `items` to the folder `parent`, in order, with everything in
/// them. The nesting is at most [`MAX_BOOKMARK_DEPTH`] deep, so this does
/// not recurse further than that.
fn write_items(
    conn: &Connection,
    parent: i64,
    items: &[Item],
    report: &mut BookmarkReport,
) -> Result<(), ImportError> {
    if items.is_empty() {
        return Ok(());
    }
    let entries: Vec<NewBookmark<'_>> = items
        .iter()
        .map(|item| match item {
            Item::Link { title, url } => NewBookmark {
                title,
                url: Some(url),
            },
            Item::Folder { title, .. } => NewBookmark { title, url: None },
        })
        .collect();
    let ids = bookmarks::append(conn, parent, &entries)?;
    for (item, id) in items.iter().zip(ids) {
        match item {
            Item::Link { .. } => report.imported += 1,
            Item::Folder { children, .. } => {
                report.folders += 1;
                write_items(conn, id, children, report)?;
            }
        }
    }
    Ok(())
}

/// Merges the pages into the history.
fn merge_history(
    conn: &Connection,
    mut set: HistorySet,
    now: i64,
) -> Result<HistoryReport, ImportError> {
    // A clock that was wrong in the other browser must not put a visit into
    // the future, where it would stay on top of the history for good.
    for page in &mut set.pages {
        page.last_visit = page.last_visit.min(now);
    }
    let stats = history::merge_imported(conn, &set.pages)?;
    Ok(HistoryReport {
        imported: stats.added,
        already_present: stats.merged,
        skipped: set.skipped + stats.skipped,
        truncated: set.truncated,
        limit: HISTORY_LIMIT,
        error: None,
    })
}
