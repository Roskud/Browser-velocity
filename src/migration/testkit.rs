//! Profiles of other browsers, made up for the tests: the files an import
//! reads, written the way those browsers write them.
//!
//! The layouts follow the browsers' own (the JSON of `Bookmarks`, the tables
//! of `History` and `places.sqlite` with the columns the real ones have), so
//! that a reader that works here has a reason to work there. They are still
//! made up: see `docs/TESTING.md` for what was checked against files written
//! by a real browser.

use std::{fs, path::Path};

use rusqlite::{params, Connection};
use serde_json::{json, Value};

/// What went wrong while a fixture was written.
pub type Outcome<T = ()> = Result<T, String>;

fn text(err: impl std::fmt::Display) -> String {
    err.to_string()
}

/// A bookmark, a folder, or (Firefox) a separator.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Mark {
    Link { title: String, url: String },
    Folder { title: String, children: Vec<Mark> },
    Separator,
}

impl Mark {
    pub fn link(title: &str, url: &str) -> Mark {
        Mark::Link {
            title: title.to_string(),
            url: url.to_string(),
        }
    }

    pub fn folder(title: &str, children: Vec<Mark>) -> Mark {
        Mark::Folder {
            title: title.to_string(),
            children,
        }
    }
}

/// An address in a history.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Page {
    pub url: String,
    pub title: String,
    pub visits: i64,
    pub typed: i64,
    /// Unix time in milliseconds.
    pub last_visit: i64,
    pub hidden: bool,
}

impl Page {
    pub fn new(url: &str, title: &str, visits: i64, last_visit: i64) -> Page {
        Page {
            url: url.to_string(),
            title: title.to_string(),
            visits,
            typed: 0,
            last_visit,
            hidden: false,
        }
    }
}

/// Unix milliseconds as the Chromium family keeps time: microseconds since
/// 1601.
pub fn chromium_time(unix_ms: i64) -> i64 {
    unix_ms * 1000 + 11_644_473_600_000_000
}

// ---- the Chromium family ------------------------------------------------------

fn chromium_node(mark: &Mark, next_id: &mut u64) -> Option<Value> {
    *next_id += 1;
    let id = next_id.to_string();
    let guid = format!("00000000-0000-4000-a000-{:012}", *next_id);
    match mark {
        Mark::Link { title, url } => Some(json!({
            "date_added": "13348540800000000",
            "date_last_used": "0",
            "guid": guid,
            "id": id,
            "meta_info": { "power_bookmark_meta": "" },
            "name": title,
            "type": "url",
            "url": url,
        })),
        Mark::Folder { title, children } => Some(json!({
            "children": children
                .iter()
                .filter_map(|child| chromium_node(child, next_id))
                .collect::<Vec<_>>(),
            "date_added": "13348540800000000",
            "date_last_used": "0",
            "date_modified": "13348540800000000",
            "guid": guid,
            "id": id,
            "name": title,
            "type": "folder",
        })),
        Mark::Separator => None,
    }
}

/// The text of a `Bookmarks` file with these three roots.
pub fn chromium_bookmarks(bar: &[Mark], other: &[Mark], mobile: &[Mark]) -> Value {
    // The three roots have the ids 1 to 3.
    let mut next_id = 3;
    let mut root = |id: &str, guid: &str, name: &str, marks: &[Mark]| {
        json!({
            "children": marks
                .iter()
                .filter_map(|mark| chromium_node(mark, &mut next_id))
                .collect::<Vec<_>>(),
            "date_added": "13348540800000000",
            "date_last_used": "0",
            "date_modified": "0",
            "guid": guid,
            "id": id,
            "name": name,
            "type": "folder",
        })
    };
    json!({
        "checksum": "8a9c1c1b7fd6f0a1a6e3a4b3a8f4f1b2",
        "roots": {
            "bookmark_bar": root("1", "0bc5d13f-2cba-5d74-951f-3f233fe6c908", "Bookmarks bar", bar),
            "other": root("2", "82b081ec-3dd3-529c-8475-ab6c344590dd", "Other bookmarks", other),
            "synced": root("3", "4cf2e351-0e85-532b-bb37-df045d8f8d0f", "Mobile bookmarks", mobile),
        },
        "version": 1,
    })
}

/// Writes `Bookmarks` into a profile directory (creating the directory).
pub fn write_chromium_bookmarks(
    profile: &Path,
    bar: &[Mark],
    other: &[Mark],
    mobile: &[Mark],
) -> Outcome {
    fs::create_dir_all(profile).map_err(text)?;
    let document = chromium_bookmarks(bar, other, mobile);
    let pretty = serde_json::to_string_pretty(&document).map_err(text)?;
    fs::write(profile.join("Bookmarks"), pretty).map_err(text)
}

/// Writes `History` into a profile directory (creating the directory).
pub fn write_chromium_history(profile: &Path, pages: &[Page]) -> Outcome {
    fs::create_dir_all(profile).map_err(text)?;
    let conn = Connection::open(profile.join("History")).map_err(text)?;
    conn.execute_batch(
        "CREATE TABLE meta(key LONGVARCHAR NOT NULL UNIQUE PRIMARY KEY, value LONGVARCHAR);
         INSERT INTO meta VALUES ('version', '70'), ('last_compatible_version', '16');
         CREATE TABLE urls(
             id INTEGER PRIMARY KEY AUTOINCREMENT,
             url LONGVARCHAR,
             title LONGVARCHAR,
             visit_count INTEGER DEFAULT 0 NOT NULL,
             typed_count INTEGER DEFAULT 0 NOT NULL,
             last_visit_time INTEGER NOT NULL,
             hidden INTEGER DEFAULT 0 NOT NULL);
         CREATE INDEX urls_url_index ON urls (url);
         CREATE TABLE visits(
             id INTEGER PRIMARY KEY AUTOINCREMENT,
             url INTEGER NOT NULL,
             visit_time INTEGER NOT NULL,
             from_visit INTEGER,
             external_referrer_url TEXT,
             transition INTEGER DEFAULT 0 NOT NULL,
             segment_id INTEGER,
             visit_duration INTEGER DEFAULT 0 NOT NULL,
             incremented_omnibox_typed_score BOOLEAN DEFAULT FALSE NOT NULL,
             opener_visit INTEGER,
             originator_cache_guid TEXT,
             originator_visit_id INTEGER,
             originator_from_visit INTEGER,
             originator_opener_visit INTEGER,
             is_known_to_sync BOOLEAN DEFAULT FALSE NOT NULL,
             consider_for_ntp_most_visited BOOLEAN DEFAULT FALSE NOT NULL,
             visited_link_id INTEGER DEFAULT 0 NOT NULL,
             app_id TEXT);
         CREATE INDEX visits_url_index ON visits (url);
         CREATE INDEX visits_time_index ON visits (visit_time);",
    )
    .map_err(text)?;
    conn.execute_batch("BEGIN").map_err(text)?;
    for page in pages {
        let time = chromium_time(page.last_visit);
        conn.execute(
            "INSERT INTO urls (url, title, visit_count, typed_count, last_visit_time, hidden)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                page.url,
                page.title,
                page.visits,
                page.typed,
                time,
                page.hidden as i64
            ],
        )
        .map_err(text)?;
        conn.execute(
            "INSERT INTO visits (url, visit_time, transition) VALUES (?1, ?2, 805306368)",
            params![conn.last_insert_rowid(), time],
        )
        .map_err(text)?;
    }
    conn.execute_batch("COMMIT").map_err(text)
}

/// Writes `Local State` into a user-data directory: the names the browser
/// shows for its profiles, by profile directory.
pub fn write_local_state(user_data: &Path, names: &[(&str, &str)]) -> Outcome {
    fs::create_dir_all(user_data).map_err(text)?;
    let cache: serde_json::Map<String, Value> = names
        .iter()
        .map(|(directory, name)| {
            (
                directory.to_string(),
                json!({
                    "active_time": 1704067200.0,
                    "avatar_icon": "chrome://theme/IDR_PROFILE_AVATAR_26",
                    "is_using_default_name": false,
                    "name": name,
                }),
            )
        })
        .collect();
    let state = json!({
        "profile": {
            "info_cache": cache,
            "last_used": names.first().map(|(directory, _)| *directory).unwrap_or("Default"),
        },
        "uninstall_metrics": { "installation_date2": "1704067200" },
    });
    fs::write(user_data.join("Local State"), state.to_string()).map_err(text)
}

/// The update address of the Chrome Web Store, as its packages carry it.
pub const CHROME_WEB_STORE_UPDATES: &str = "https://clients2.google.com/service/update2/crx";
/// The update address of Edge Add-ons.
pub const EDGE_ADDONS_UPDATES: &str = "https://edge.microsoft.com/extensionwebstorebase/v1/crx";

/// A manifest as a store hands it out: its name a message of its own
/// (`__MSG_name__`), and the store's update address.
pub fn extension_manifest(version: &str, update_url: Option<&str>) -> Value {
    let mut manifest = json!({
        "manifest_version": 3,
        "name": "__MSG_name__",
        "description": "__MSG_description__",
        "default_locale": "en",
        "version": version,
        "permissions": ["storage"],
        "action": { "default_popup": "popup.html" },
        "icons": { "48": "icon48.png" },
    });
    if let Some(update_url) = update_url {
        manifest["update_url"] = json!(update_url);
    }
    manifest
}

/// An entry of `extensions.settings` as current versions write it: where
/// the extension came from (`location`), where its files are (`path`),
/// switched on or not (a list of reasons to be off), and whatever `extra`
/// adds or replaces.
pub fn extension_entry(location: i64, path: &str, enabled: bool, extra: Value) -> Value {
    let mut entry = json!({
        "active_permissions": { "api": ["storage"], "explicit_host": [], "manifest_permissions": [], "scriptable_host": [] },
        "commands": {},
        "content_settings": [],
        "creation_flags": 9,
        "disable_reasons": if enabled { json!([]) } else { json!([1]) },
        "first_install_time": "13370000000000000",
        "from_webstore": location == 1,
        "granted_permissions": { "api": ["storage"], "explicit_host": [], "manifest_permissions": [], "scriptable_host": [] },
        "incognito_content_settings": [],
        "incognito_preferences": {},
        "last_update_time": "13370000000000000",
        "location": location,
        "newAllowFileAccess": true,
        "path": path,
        "preferences": {},
        "regular_only_preferences": {},
        "was_installed_by_default": false,
        "was_installed_by_oem": false,
        "withholding_permissions": false,
    });
    if let (Some(entry), Some(extra)) = (entry.as_object_mut(), extra.as_object()) {
        for (key, value) in extra {
            entry.insert(key.clone(), value.clone());
        }
    }
    entry
}

/// Writes the files of a packed extension where the Chromium family keeps
/// them: `Extensions/<id>/<version folder>/` of the profile, with its
/// manifest and the messages of `locales` (a language and the name in it).
pub fn write_extension_files(
    profile: &Path,
    id: &str,
    folder: &str,
    manifest: &Value,
    locales: &[(&str, &str)],
) -> Outcome {
    let dir = profile.join("Extensions").join(id).join(folder);
    fs::create_dir_all(&dir).map_err(text)?;
    fs::write(dir.join("manifest.json"), manifest.to_string()).map_err(text)?;
    fs::write(
        dir.join("popup.html"),
        b"<!doctype html><title>popup</title>",
    )
    .map_err(text)?;
    for (language, name) in locales {
        let messages = dir.join("_locales").join(language);
        fs::create_dir_all(&messages).map_err(text)?;
        let document = json!({
            "name": { "message": name, "description": "The name of the extension." },
            "description": { "message": "Does something useful." },
        });
        fs::write(messages.join("messages.json"), document.to_string()).map_err(text)?;
    }
    Ok(())
}

/// Writes a preference file (`Preferences`, `Secure Preferences`) into a
/// profile directory: the extensions' entries by identifier, the ones on
/// the toolbar, and some of what else such a file holds.
pub fn write_preferences(profile: &Path, file: &str, settings: Value, pinned: &[&str]) -> Outcome {
    fs::create_dir_all(profile).map_err(text)?;
    let document = json!({
        "browser": { "has_seen_welcome_page": true, "window_placement": { "maximized": true } },
        "extensions": {
            "alerts": { "initialized": true },
            "chrome_url_overrides": {},
            "last_chrome_version": "142.0.3595.53",
            "pinned_extensions": pinned,
            "settings": settings,
        },
        "protection": { "macs": { "extensions": { "settings": {} } } },
    });
    fs::write(profile.join(file), document.to_string()).map_err(text)
}

// ---- Firefox ----------------------------------------------------------------

/// What a Firefox profile has.
#[derive(Clone, Debug, Default)]
pub struct FirefoxProfile {
    pub toolbar: Vec<Mark>,
    pub menu: Vec<Mark>,
    pub unfiled: Vec<Mark>,
    pub mobile: Vec<Mark>,
    /// Tags: a name and the addresses that carry it.
    pub tags: Vec<(String, Vec<String>)>,
    pub pages: Vec<Page>,
}

struct Places<'a> {
    conn: &'a Connection,
    next_guid: u64,
}

impl Places<'_> {
    fn guid(&mut self) -> String {
        self.next_guid += 1;
        format!("fixture{:05}", self.next_guid)
    }

    /// The row of an address, created if it is not there.
    fn place(&mut self, url: &str, title: &str) -> Outcome<i64> {
        let known = self
            .conn
            .query_row("SELECT id FROM moz_places WHERE url = ?1", [url], |row| {
                row.get::<_, i64>(0)
            });
        if let Ok(id) = known {
            return Ok(id);
        }
        let guid = self.guid();
        self.conn
            .execute(
                "INSERT INTO moz_places (url, title, rev_host, guid, foreign_count)
                 VALUES (?1, ?2, '', ?3, 1)",
                params![url, title, guid],
            )
            .map_err(text)?;
        Ok(self.conn.last_insert_rowid())
    }

    fn row(
        &mut self,
        kind: i64,
        place: Option<i64>,
        parent: i64,
        position: i64,
        title: Option<&str>,
    ) -> Outcome<i64> {
        let guid = self.guid();
        self.conn
            .execute(
                "INSERT INTO moz_bookmarks
                     (type, fk, parent, position, title, dateAdded, lastModified, guid)
                 VALUES (?1, ?2, ?3, ?4, ?5, 1704067200000000, 1704067200000000, ?6)",
                params![kind, place, parent, position, title, guid],
            )
            .map_err(text)?;
        Ok(self.conn.last_insert_rowid())
    }

    fn marks(&mut self, parent: i64, marks: &[Mark]) -> Outcome {
        for (position, mark) in marks.iter().enumerate() {
            let position = position as i64;
            match mark {
                Mark::Link { title, url } => {
                    let place = self.place(url, title)?;
                    self.row(1, Some(place), parent, position, Some(title))?;
                }
                Mark::Folder { title, children } => {
                    let folder = self.row(2, None, parent, position, Some(title))?;
                    self.marks(folder, children)?;
                }
                Mark::Separator => {
                    self.row(3, None, parent, position, None)?;
                }
            }
        }
        Ok(())
    }
}

/// Writes `places.sqlite` into a profile directory (creating the directory).
pub fn write_firefox_profile(profile: &Path, content: &FirefoxProfile) -> Outcome {
    fs::create_dir_all(profile).map_err(text)?;
    let conn = Connection::open(profile.join("places.sqlite")).map_err(text)?;
    conn.execute_batch(
        "CREATE TABLE moz_places (
             id INTEGER PRIMARY KEY,
             url LONGVARCHAR,
             title LONGVARCHAR,
             rev_host LONGVARCHAR,
             visit_count INTEGER DEFAULT 0,
             hidden INTEGER DEFAULT 0 NOT NULL,
             typed INTEGER DEFAULT 0 NOT NULL,
             frecency INTEGER DEFAULT -1 NOT NULL,
             last_visit_date INTEGER,
             guid TEXT,
             foreign_count INTEGER DEFAULT 0 NOT NULL,
             url_hash INTEGER DEFAULT 0 NOT NULL,
             description TEXT,
             preview_image_url TEXT,
             site_name TEXT,
             origin_id INTEGER,
             recalc_frecency INTEGER NOT NULL DEFAULT 0,
             alt_frecency INTEGER,
             recalc_alt_frecency INTEGER NOT NULL DEFAULT 0);
         CREATE INDEX moz_places_url_index ON moz_places (url);
         CREATE TABLE moz_historyvisits (
             id INTEGER PRIMARY KEY,
             from_visit INTEGER,
             place_id INTEGER,
             visit_date INTEGER,
             visit_type INTEGER,
             session INTEGER,
             source INTEGER DEFAULT 0 NOT NULL,
             triggeringPlaceId INTEGER);
         CREATE TABLE moz_bookmarks (
             id INTEGER PRIMARY KEY,
             type INTEGER,
             fk INTEGER DEFAULT NULL,
             parent INTEGER,
             position INTEGER,
             title LONGVARCHAR,
             keyword_id INTEGER,
             folder_type TEXT,
             dateAdded INTEGER,
             lastModified INTEGER,
             guid TEXT,
             syncStatus INTEGER NOT NULL DEFAULT 0,
             syncChangeCounter INTEGER NOT NULL DEFAULT 1);
         INSERT INTO moz_bookmarks (id, type, parent, position, title, guid) VALUES
             (1, 2, 0, 0, '', 'root________'),
             (2, 2, 1, 0, 'menu', 'menu________'),
             (3, 2, 1, 1, 'toolbar', 'toolbar_____'),
             (4, 2, 1, 2, 'tags', 'tags________'),
             (5, 2, 1, 3, 'unfiled', 'unfiled_____'),
             (6, 2, 1, 4, 'mobile', 'mobile______');",
    )
    .map_err(text)?;
    conn.execute_batch("BEGIN").map_err(text)?;
    let mut places = Places {
        conn: &conn,
        next_guid: 0,
    };
    for (root, marks) in [
        (2, &content.menu),
        (3, &content.toolbar),
        (5, &content.unfiled),
        (6, &content.mobile),
    ] {
        places.marks(root, marks)?;
    }
    // A tag is a folder under the tags root with a bookmark row per address.
    for (position, (tag, urls)) in content.tags.iter().enumerate() {
        let folder = places.row(2, None, 4, position as i64, Some(tag))?;
        for (position, url) in urls.iter().enumerate() {
            let place = places.place(url, "")?;
            places.row(1, Some(place), folder, position as i64, None)?;
        }
    }
    for page in &content.pages {
        let place = places.place(&page.url, &page.title)?;
        let time = page.last_visit * 1000;
        conn.execute(
            "UPDATE moz_places SET title = ?2, visit_count = ?3, typed = ?4,
                 last_visit_date = ?5, hidden = ?6
             WHERE id = ?1",
            params![
                place,
                page.title,
                page.visits,
                page.typed,
                time,
                page.hidden as i64
            ],
        )
        .map_err(text)?;
        conn.execute(
            "INSERT INTO moz_historyvisits (place_id, visit_date, visit_type) VALUES (?1, ?2, 1)",
            params![place, time],
        )
        .map_err(text)?;
    }
    conn.execute_batch("COMMIT").map_err(text)
}

/// Writes `profiles.ini` into a Firefox data directory: a name and a path
/// (relative to that directory, with forward slashes) per profile.
pub fn write_profiles_ini(base: &Path, profiles: &[(&str, &str)]) -> Outcome {
    fs::create_dir_all(base).map_err(text)?;
    let mut ini = String::new();
    for (index, (name, path)) in profiles.iter().enumerate() {
        ini.push_str(&format!(
            "[Profile{index}]\nName={name}\nIsRelative=1\nPath={path}\n"
        ));
        if index == 0 {
            ini.push_str("Default=1\n");
        }
        ini.push('\n');
    }
    ini.push_str("[General]\nStartWithLastProfile=1\nVersion=2\n");
    fs::write(base.join("profiles.ini"), ini).map_err(text)
}

/// As [`write_profiles_ini`], but for one entry written exactly as given -
/// `relative` and `path` both as asked, with no normalizing - to drive a
/// listed path discovery must refuse to follow (a ".." that would walk out
/// of `base`, or an absolute path elsewhere entirely).
pub fn write_profiles_ini_untrusted(
    base: &Path,
    name: &str,
    relative: bool,
    path: &str,
) -> Outcome {
    fs::create_dir_all(base).map_err(text)?;
    let ini = format!(
        "[Profile0]\nName={name}\nIsRelative={}\nPath={path}\nDefault=1\n\n\
         [General]\nStartWithLastProfile=1\nVersion=2\n",
        i32::from(relative)
    );
    fs::write(base.join("profiles.ini"), ini).map_err(text)
}

/// A cookie as a fixture writes it: in the clear (Firefox keeps every value
/// so; a Chromium profile written here has no encrypted ones).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FixtureCookie {
    pub host: String,
    pub name: String,
    pub value: String,
    pub path: String,
    /// Seconds since the Unix epoch; 0 for a session cookie.
    pub expires_unix_s: i64,
    pub secure: bool,
    pub http_only: bool,
}

impl FixtureCookie {
    pub fn new(host: &str, name: &str, value: &str) -> FixtureCookie {
        FixtureCookie {
            host: host.into(),
            name: name.into(),
            value: value.into(),
            path: "/".into(),
            expires_unix_s: 4_000_000_000,
            secure: true,
            http_only: true,
        }
    }
}

/// Writes `cookies.sqlite` into a Firefox profile directory, with the
/// columns of `moz_cookies` Firefox has.
pub fn write_firefox_cookies(profile: &Path, cookies: &[FixtureCookie]) -> Outcome {
    fs::create_dir_all(profile).map_err(text)?;
    let conn = Connection::open(profile.join("cookies.sqlite")).map_err(text)?;
    conn.execute_batch(
        "CREATE TABLE moz_cookies (
             id INTEGER PRIMARY KEY, originAttributes TEXT NOT NULL DEFAULT '',
             name TEXT, value TEXT, host TEXT, path TEXT, expiry INTEGER,
             lastAccessed INTEGER, creationTime INTEGER, isSecure INTEGER,
             isHttpOnly INTEGER, inBrowserElement INTEGER DEFAULT 0,
             sameSite INTEGER DEFAULT 0, rawSameSite INTEGER DEFAULT 0,
             schemeMap INTEGER DEFAULT 0, isPartitionedAttributeSet INTEGER DEFAULT 0);",
    )
    .map_err(text)?;
    for cookie in cookies {
        conn.execute(
            "INSERT INTO moz_cookies (name, value, host, path, expiry, lastAccessed,
                 creationTime, isSecure, isHttpOnly, sameSite)
             VALUES (?1, ?2, ?3, ?4, ?5, 0, 0, ?6, ?7, 1)",
            params![
                cookie.name,
                cookie.value,
                cookie.host,
                cookie.path,
                cookie.expires_unix_s,
                cookie.secure as i64,
                cookie.http_only as i64
            ],
        )
        .map_err(text)?;
    }
    Ok(())
}

/// Writes `Network/Cookies` into a Chromium profile directory, with the
/// columns of the `cookies` table of current versions; values in the clear.
pub fn write_chromium_cookies(profile: &Path, cookies: &[FixtureCookie]) -> Outcome {
    let network = profile.join("Network");
    fs::create_dir_all(&network).map_err(text)?;
    let conn = Connection::open(network.join("Cookies")).map_err(text)?;
    conn.execute_batch(
        "CREATE TABLE meta(key LONGVARCHAR NOT NULL UNIQUE PRIMARY KEY, value LONGVARCHAR);
         INSERT INTO meta VALUES ('version', '24'), ('last_compatible_version', '24');
         CREATE TABLE cookies(
             creation_utc INTEGER NOT NULL, host_key TEXT NOT NULL, top_frame_site_key TEXT NOT NULL,
             name TEXT NOT NULL, value TEXT NOT NULL, encrypted_value BLOB NOT NULL,
             path TEXT NOT NULL, expires_utc INTEGER NOT NULL, is_secure INTEGER NOT NULL,
             is_httponly INTEGER NOT NULL, last_access_utc INTEGER NOT NULL,
             has_expires INTEGER NOT NULL, is_persistent INTEGER NOT NULL,
             priority INTEGER NOT NULL, samesite INTEGER NOT NULL, source_scheme INTEGER NOT NULL,
             source_port INTEGER NOT NULL, last_update_utc INTEGER NOT NULL,
             source_type INTEGER NOT NULL, has_cross_site_ancestor INTEGER NOT NULL);",
    )
    .map_err(text)?;
    for cookie in cookies {
        let persistent = cookie.expires_unix_s > 0;
        let expires = if persistent {
            chromium_time(cookie.expires_unix_s * 1000)
        } else {
            0
        };
        conn.execute(
            "INSERT INTO cookies VALUES
                 (0, ?1, '', ?2, ?3, X'', ?4, ?5, ?6, ?7, 0, ?8, ?8, 1, 1, 2, 443, 0, 0, 0)",
            params![
                cookie.host,
                cookie.name,
                cookie.value,
                cookie.path,
                expires,
                cookie.secure as i64,
                cookie.http_only as i64,
                persistent as i64
            ],
        )
        .map_err(text)?;
    }
    Ok(())
}

/// Encrypts a cookie value as Chromium does (`v10`: AES-256-GCM, a 12-byte
/// nonce before the text and the tag after it).
pub fn seal_v10(key: &[u8; 32], nonce: &[u8; 12], value: &[u8]) -> Vec<u8> {
    use ring::aead;
    let unbound = aead::UnboundKey::new(&aead::AES_256_GCM, key).expect("a 32-byte key");
    let sealing = aead::LessSafeKey::new(unbound);
    let mut buffer = value.to_vec();
    let tag = sealing
        .seal_in_place_separate_tag(
            aead::Nonce::assume_unique_for_key(*nonce),
            aead::Aad::empty(),
            &mut buffer,
        )
        .expect("sealing cannot fail");
    let mut out = b"v10".to_vec();
    out.extend_from_slice(nonce);
    out.extend_from_slice(&buffer);
    out.extend_from_slice(tag.as_ref());
    out
}

/// Writes `Network/Cookies` as current Chromium versions do: every value
/// encrypted with `key`, bound to its domain (version 24).
pub fn write_chromium_cookies_sealed(
    profile: &Path,
    cookies: &[FixtureCookie],
    key: &[u8; 32],
) -> Outcome {
    write_chromium_cookies(profile, &[])?;
    let conn = Connection::open(profile.join("Network").join("Cookies")).map_err(text)?;
    for (index, cookie) in cookies.iter().enumerate() {
        let digest = ring::digest::digest(&ring::digest::SHA256, cookie.host.as_bytes());
        let mut bound = digest.as_ref().to_vec();
        bound.extend_from_slice(cookie.value.as_bytes());
        let mut nonce = [0u8; 12];
        nonce[..8].copy_from_slice(&(index as u64).to_le_bytes());
        let sealed = seal_v10(key, &nonce, &bound);
        let expires = if cookie.expires_unix_s > 0 {
            chromium_time(cookie.expires_unix_s * 1000)
        } else {
            0
        };
        conn.execute(
            "INSERT INTO cookies VALUES
                 (0, ?1, '', ?2, '', ?3, ?4, ?5, ?6, ?7, 0, ?8, ?8, 1, 1, 2, 443, 0, 0, 0)",
            params![
                cookie.host,
                cookie.name,
                sealed,
                cookie.path,
                expires,
                cookie.secure as i64,
                cookie.http_only as i64,
                (cookie.expires_unix_s > 0) as i64
            ],
        )
        .map_err(text)?;
    }
    Ok(())
}

/// Writes `Local State` with the cookie key as Chromium keeps it: wrapped
/// (`wrapped` is what DPAPI made of it), prefixed with "DPAPI", in base64.
pub fn write_local_state_key(user_data: &Path, wrapped: &[u8]) -> Outcome {
    use base64::Engine as _;
    fs::create_dir_all(user_data).map_err(text)?;
    let mut prefixed = b"DPAPI".to_vec();
    prefixed.extend_from_slice(wrapped);
    let document = json!({
        "os_crypt": {
            "encrypted_key": base64::engine::general_purpose::STANDARD.encode(prefixed)
        }
    });
    fs::write(user_data.join("Local State"), document.to_string()).map_err(text)
}

/// One tab for [`write_chromium_session`]: window id, position, URL and title.
pub struct SessionTab<'a> {
    pub window_id: i32,
    pub tab_id: i32,
    pub index: i32,
    pub url: &'a str,
    pub title: &'a str,
}

impl<'a> SessionTab<'a> {
    pub fn new(window_id: i32, tab_id: i32, index: i32, url: &'a str, title: &'a str) -> Self {
        Self {
            window_id,
            tab_id,
            index,
            url,
            title,
        }
    }
}

/// Packs one Chromium SNSS command record (`[size: u16 LE][cmd: u8][body]`).
pub fn snss_command(cmd: u8, body: &[u8]) -> Vec<u8> {
    let size = u16::try_from(1 + body.len()).expect("SNSS command fits u16");
    let mut out = size.to_le_bytes().to_vec();
    out.push(cmd);
    out.extend_from_slice(body);
    out
}

/// Packs `cmd = 6` (`UpdateTabNavigation`) in Chromium's `base::Pickle` wire shape.
pub fn snss_nav_command(tab_id: i32, nav_index: i32, url: &str, title: &str) -> Vec<u8> {
    let mut pickle = Vec::new();
    pickle.extend_from_slice(&tab_id.to_le_bytes());
    pickle.extend_from_slice(&nav_index.to_le_bytes());
    let u = url.as_bytes();
    pickle.extend_from_slice(&(i32::try_from(u.len()).unwrap()).to_le_bytes());
    pickle.extend_from_slice(u);
    pickle.resize((pickle.len() + 3) & !3, 0);
    let t16: Vec<u16> = title.encode_utf16().collect();
    pickle.extend_from_slice(&(i32::try_from(t16.len()).unwrap()).to_le_bytes());
    for unit in t16 {
        pickle.extend_from_slice(&unit.to_le_bytes());
    }
    pickle.resize((pickle.len() + 3) & !3, 0);

    let mut body = u32::try_from(pickle.len()).unwrap().to_le_bytes().to_vec();
    body.extend_from_slice(&pickle);
    snss_command(6, &body)
}

/// Encodes open tabs into a Chromium `SNSS` v3 binary stream.
pub fn encode_chromium_session(tabs: &[SessionTab<'_>]) -> Vec<u8> {
    let mut out = b"SNSS".to_vec();
    out.extend_from_slice(&3i32.to_le_bytes());
    let mut seen_windows = Vec::new();
    for tab in tabs {
        if !seen_windows.contains(&tab.window_id) {
            seen_windows.push(tab.window_id);
            let mut body = tab.window_id.to_le_bytes().to_vec();
            body.extend_from_slice(&0i32.to_le_bytes()); // TYPE_NORMAL
            out.extend_from_slice(&snss_command(9, &body));
        }
        let mut tw = tab.window_id.to_le_bytes().to_vec();
        tw.extend_from_slice(&tab.tab_id.to_le_bytes());
        out.extend_from_slice(&snss_command(0, &tw));

        let mut ti = tab.tab_id.to_le_bytes().to_vec();
        ti.extend_from_slice(&tab.index.to_le_bytes());
        out.extend_from_slice(&snss_command(2, &ti));

        out.extend_from_slice(&snss_nav_command(tab.tab_id, 0, tab.url, tab.title));

        let mut sel = tab.tab_id.to_le_bytes().to_vec();
        sel.extend_from_slice(&0i32.to_le_bytes());
        out.extend_from_slice(&snss_command(7, &sel));
    }
    out
}

/// Writes `Sessions/Session_<stamp>` inside a Chromium `profile`.
pub fn write_chromium_session(profile: &Path, stamp: &str, bytes: &[u8]) -> Outcome {
    let dir = profile.join("Sessions");
    fs::create_dir_all(&dir).map_err(text)?;
    fs::write(dir.join(format!("Session_{stamp}")), bytes).map_err(text)
}
