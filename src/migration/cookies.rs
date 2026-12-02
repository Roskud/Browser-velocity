//! Reading cookies (the sites a user is signed in to) from another browser
//! on this computer.
//!
//! Cookies do not go into Velocity's database like bookmarks and history;
//! they are handed to the web engine's own cookie store (on Windows, through
//! WebView2's cookie manager - see [`crate::webview::win`]). This module only
//! reads, decrypts and filters them.
//!
//! * **Firefox** keeps cookies in `cookies.sqlite` (`moz_cookies`), in the
//!   clear.
//! * **Chromium** keeps them in `Cookies` (`Network/Cookies` in newer
//!   versions). Each value is encrypted. The older scheme (`v10`/`v11`) is
//!   AES-256-GCM with a key kept in `Local State`, wrapped by Windows DPAPI
//!   for the current user - so the same user can unwrap it, as the browser
//!   itself does. The "app-bound" scheme (`v20`, Chrome 127+) needs the
//!   browser's own elevated service and cannot be read from outside; those
//!   cookies are counted, not guessed at.
//!
//! Only cookies of the ordinary, unpartitioned jar are taken: cookies of a
//! Firefox container or partitioned per top-level site (Firefox's Total
//! Cookie Protection, Chromium's CHIPS) would otherwise be flattened into one
//! cookie that every site sees. Expired cookies are left out - setting one
//! would delete the user's current cookie of the same name.
//!
//! Nothing here reads a password file.

use rusqlite::Connection;
use zeroize::{Zeroize, Zeroizing};

use super::Unusable;

/// The most cookies taken from one profile.
pub const MAX_COOKIES: usize = 20_000;
/// The most rows looked at, whatever they hold.
const MAX_ROWS: usize = 4 * MAX_COOKIES;
/// The largest name and value together, in bytes (what browsers accept).
const MAX_COOKIE_BYTES: usize = 4096;
/// The largest `Local State` read for the key (as large as the search for
/// profiles reads).
pub const MAX_LOCAL_STATE_BYTES: u64 = 32 * 1024 * 1024;

/// How a cookie restricts cross-site sending.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SameSite {
    /// No attribute: the engine treats it as `Lax`.
    Unspecified,
    None,
    Lax,
    Strict,
}

/// A cookie read from another browser, ready to be put into the engine's
/// cookie store.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cookie {
    /// The cookie's domain, as stored (a leading dot means every subdomain).
    pub host: String,
    pub name: String,
    pub value: String,
    pub path: String,
    /// Seconds since the Unix epoch, or `None` for a session cookie.
    pub expires_unix_s: Option<i64>,
    pub secure: bool,
    pub http_only: bool,
    pub same_site: SameSite,
}

/// The cookies of one profile, with what could not be used.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CookieSet {
    pub cookies: Vec<Cookie>,
    /// Rows that were not usable: no host or name, a value that is not text,
    /// too large, expired, of a container or partitioned, or for the
    /// browser's own addresses.
    pub skipped: usize,
    /// Cookies under app-bound encryption: only their own browser can read
    /// them.
    pub app_bound: usize,
    /// Cookies whose value did not decrypt (no key, another user's key, a
    /// damaged value).
    pub unreadable: usize,
    /// The profile had more than [`MAX_COOKIES`]; the rest was left.
    pub truncated: bool,
}

impl CookieSet {
    /// Takes `cookie` if it can be used; says whether to go on reading.
    fn offer(&mut self, cookie: Cookie, now_unix_s: i64) -> bool {
        if !usable(&cookie, now_unix_s) {
            self.skipped += 1;
            return true;
        }
        if self.cookies.len() >= MAX_COOKIES {
            self.truncated = true;
            return false;
        }
        self.cookies.push(cookie);
        true
    }
}

/// Why an exported cookie file could not be read.
#[cfg(any(shell, test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CookieFileError {
    TooLarge,
    Malformed,
}

/// Parses an exported cookie file — either Cookie-Editor / DevTools JSON
/// (`[...]` or `{"cookies":[...]}`) or Netscape `cookies.txt` — filtering out
/// expired, partitioned, oversized and localhost entries cleanly.
#[cfg(any(shell, test))]
pub(crate) fn parse_import_file(
    bytes: &[u8],
    now_unix_s: i64,
) -> Result<CookieSet, CookieFileError> {
    if bytes.len() > crate::security::ipc::MAX_MESSAGE_BYTES {
        return Err(CookieFileError::TooLarge);
    }
    let text = std::str::from_utf8(bytes).map_err(|_| CookieFileError::Malformed)?;
    let trimmed = text.trim_start_matches('\u{FEFF}').trim();
    if trimmed.is_empty() {
        return Err(CookieFileError::Malformed);
    }
    if trimmed.starts_with('[') || trimmed.starts_with('{') {
        parse_cookie_json(trimmed, now_unix_s)
    } else {
        parse_cookie_netscape(trimmed, now_unix_s)
    }
}

#[cfg(any(shell, test))]
fn parse_cookie_json(text: &str, now_unix_s: i64) -> Result<CookieSet, CookieFileError> {
    use serde_json::Value;

    let value: Value = serde_json::from_str(text).map_err(|_| CookieFileError::Malformed)?;
    let items = match &value {
        Value::Array(items) => items,
        Value::Object(map) => match map.get("cookies").and_then(Value::as_array) {
            Some(items) => items,
            None => return Err(CookieFileError::Malformed),
        },
        _ => return Err(CookieFileError::Malformed),
    };

    let mut set = CookieSet::default();
    let mut cookie_shaped = 0usize;
    for entry in items {
        let Some(obj) = entry.as_object() else {
            set.skipped += 1;
            continue;
        };
        let Some(domain) = obj.get("domain").and_then(Value::as_str) else {
            set.skipped += 1;
            continue;
        };
        let Some(name) = obj.get("name").and_then(Value::as_str) else {
            set.skipped += 1;
            continue;
        };
        cookie_shaped += 1;

        let val_str = match obj.get("value") {
            Some(Value::String(s)) => s.as_str(),
            None | Some(Value::Null) => "",
            Some(_) => {
                set.skipped += 1;
                continue;
            }
        };
        let path = match obj.get("path").and_then(Value::as_str) {
            Some(p) if !p.is_empty() => p.to_string(),
            _ => "/".to_string(),
        };
        if let Some(pk) = obj.get("partitionKey") {
            let partitioned = match pk {
                Value::Null => false,
                Value::String(s) => !s.is_empty(),
                Value::Object(m) => m
                    .get("topLevelSite")
                    .and_then(Value::as_str)
                    .is_some_and(|s| !s.is_empty()),
                _ => true,
            };
            if partitioned {
                set.skipped += 1;
                continue;
            }
        }
        let session = obj.get("session").and_then(Value::as_bool) == Some(true);
        let expires_unix_s = if session {
            None
        } else {
            match obj.get("expirationDate").or_else(|| obj.get("expires")) {
                None | Some(Value::Null) => None,
                Some(v) => {
                    let parsed = v
                        .as_f64()
                        .or_else(|| v.as_str().and_then(|s| s.trim().parse::<f64>().ok()));
                    let Some(mut num) = parsed else {
                        set.skipped += 1;
                        continue;
                    };
                    if !num.is_finite() {
                        set.skipped += 1;
                        continue;
                    }
                    if num <= 0.0 {
                        None
                    } else {
                        if num > 1_000_000_000_000.0 {
                            num /= 1000.0;
                        }
                        Some((num.min(i64::MAX as f64)).floor() as i64)
                    }
                }
            }
        };

        let raw_host = domain.trim();
        let host = match obj.get("hostOnly").and_then(Value::as_bool) {
            Some(true) => raw_host.trim_start_matches('.').to_string(),
            Some(false) => {
                if name.starts_with("__Host-") || raw_host.starts_with('.') {
                    if name.starts_with("__Host-") {
                        raw_host.trim_start_matches('.').to_string()
                    } else {
                        raw_host.to_string()
                    }
                } else {
                    format!(".{raw_host}")
                }
            }
            None => {
                if name.starts_with("__Host-") {
                    raw_host.trim_start_matches('.').to_string()
                } else {
                    raw_host.to_string()
                }
            }
        };

        let same_site = match obj
            .get("sameSite")
            .and_then(Value::as_str)
            .map(|s| s.to_ascii_lowercase())
            .as_deref()
        {
            Some("none" | "no_restriction") => SameSite::None,
            Some("lax") => SameSite::Lax,
            Some("strict") => SameSite::Strict,
            _ => SameSite::Unspecified,
        };

        let cookie = Cookie {
            host,
            name: name.to_string(),
            value: val_str.to_string(),
            path,
            expires_unix_s,
            secure: obj.get("secure").and_then(Value::as_bool).unwrap_or(false),
            http_only: obj
                .get("httpOnly")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            same_site,
        };
        if !set.offer(cookie, now_unix_s) {
            break;
        }
    }
    if !items.is_empty() && cookie_shaped == 0 {
        return Err(CookieFileError::Malformed);
    }
    Ok(set)
}

#[cfg(any(shell, test))]
fn parse_cookie_netscape(text: &str, now_unix_s: i64) -> Result<CookieSet, CookieFileError> {
    fn parse_bool(s: &str) -> Option<bool> {
        let trimmed = s.trim();
        if trimmed.eq_ignore_ascii_case("true") {
            Some(true)
        } else if trimmed.eq_ignore_ascii_case("false") {
            Some(false)
        } else {
            None
        }
    }

    let mut set = CookieSet::default();
    let mut saw_header = false;
    let mut parsed_rows = 0usize;
    let mut bad_rows = 0usize;

    for raw_line in text.lines() {
        let line = raw_line.trim_end_matches('\r');
        if line.trim().is_empty() {
            continue;
        }
        let (http_only, row) = if let Some(rest) = line.strip_prefix("#HttpOnly_") {
            (true, rest)
        } else if line.starts_with('#') {
            let lower = line.to_ascii_lowercase();
            if lower.contains("netscape") || lower.contains("http cookie file") {
                saw_header = true;
            }
            continue;
        } else {
            (false, line)
        };

        let mut cols = row.splitn(7, '\t');
        let (
            Some(raw_host),
            Some(sub_s),
            Some(raw_path),
            Some(sec_s),
            Some(exp_s),
            Some(name),
            Some(value),
        ) = (
            cols.next(),
            cols.next(),
            cols.next(),
            cols.next(),
            cols.next(),
            cols.next(),
            cols.next(),
        )
        else {
            bad_rows += 1;
            continue;
        };
        let (Some(include_subdomains), Some(secure), Ok(exp)) = (
            parse_bool(sub_s),
            parse_bool(sec_s),
            exp_s.trim().parse::<i64>(),
        ) else {
            bad_rows += 1;
            continue;
        };
        parsed_rows += 1;
        let raw_host = raw_host.trim();
        let host = if name.starts_with("__Host-") || !include_subdomains {
            raw_host.trim_start_matches('.').to_string()
        } else if raw_host.starts_with('.') {
            raw_host.to_string()
        } else {
            format!(".{raw_host}")
        };
        let cookie = Cookie {
            host,
            name: name.to_string(),
            value: value.to_string(),
            path: if raw_path.is_empty() {
                "/".to_string()
            } else {
                raw_path.to_string()
            },
            expires_unix_s: (exp > 0).then_some(exp),
            secure,
            http_only,
            same_site: SameSite::Unspecified,
        };
        if !set.offer(cookie, now_unix_s) {
            break;
        }
    }
    if parsed_rows == 0 && !saw_header {
        return Err(CookieFileError::Malformed);
    }
    set.skipped += bad_rows;
    Ok(set)
}

/// Is a cookie one to hand to the engine?
fn usable(cookie: &Cookie, now_unix_s: i64) -> bool {
    let host = cookie.host.trim_start_matches('.').to_ascii_lowercase();
    !host.is_empty()
        && !cookie.name.is_empty()
        && cookie.name.len() + cookie.value.len() <= MAX_COOKIE_BYTES
        // An expired cookie would only delete the current one.
        && cookie.expires_unix_s.is_none_or(|expires| expires > now_unix_s)
        // The browser's own documents live under "*.localhost".
        && host != "localhost"
        && !host.ends_with(".localhost")
}

/// Does `table` of the database behind `conn` have `column`? Columns came
/// and went between versions.
fn has_column(conn: &Connection, table: &str, column: &str) -> bool {
    conn.prepare(&format!("SELECT * FROM {table} LIMIT 0"))
        .map(|statement| statement.column_names().any(|name| name == column))
        .unwrap_or(false)
}

/// A text column that must be text: `None` for a blob or anything else.
fn text(row: &rusqlite::Row<'_>, index: usize) -> Option<String> {
    match row.get_ref(index).ok()? {
        rusqlite::types::ValueRef::Text(bytes) => String::from_utf8(bytes.to_vec()).ok(),
        rusqlite::types::ValueRef::Null => Some(String::new()),
        _ => None,
    }
}

// ---------------------------------------------------------------- Firefox --

/// Reads cookies from a Firefox `cookies.sqlite`. The values are not
/// encrypted. `now_unix_s` tells expired cookies.
pub(crate) fn read_firefox(conn: &Connection, now_unix_s: i64) -> Result<CookieSet, Unusable> {
    super::require_table(conn, "moz_cookies")?;
    // Cookies of a container (`^userContextId=`) or partitioned per site
    // (`^partitionKey=`) carry origin attributes; the ordinary jar has none.
    let ordinary = if has_column(conn, "moz_cookies", "originAttributes") {
        "originAttributes = ''"
    } else {
        "1"
    };
    let order = if has_column(conn, "moz_cookies", "lastAccessed") {
        "ORDER BY lastAccessed DESC"
    } else {
        ""
    };
    let partitioned: i64 = conn.query_row(
        &format!("SELECT count(*) FROM moz_cookies WHERE NOT ({ordinary})"),
        [],
        |row| row.get(0),
    )?;
    let mut set = CookieSet {
        skipped: partitioned.max(0) as usize,
        ..CookieSet::default()
    };
    let mut statement = conn.prepare(&format!(
        "SELECT host, name, value, path, expiry, isSecure, isHttpOnly, sameSite
         FROM moz_cookies WHERE {ordinary} {order} LIMIT ?1"
    ))?;
    let mut rows = statement.query([MAX_ROWS as i64 + 1])?;
    let mut seen = 0;
    while let Some(row) = rows.next()? {
        seen += 1;
        if seen > MAX_ROWS {
            set.truncated = true;
            break;
        }
        let (Some(host), Some(name), Some(value)) = (text(row, 0), text(row, 1), text(row, 2))
        else {
            set.skipped += 1;
            continue;
        };
        // Seconds, or milliseconds in newer versions: no cookie expires in
        // the year 5000, so a number that large is milliseconds. Firefox
        // keeps no session cookies here; a time not above zero is no time.
        let expiry = match row.get::<_, i64>(4).unwrap_or(0) {
            ms if ms > 100_000_000_000 => ms / 1000,
            seconds => seconds,
        };
        if expiry <= 0 {
            set.skipped += 1;
            continue;
        }
        let cookie = Cookie {
            host,
            name,
            value,
            path: text(row, 3)
                .filter(|path| path.starts_with('/'))
                .unwrap_or_else(|| "/".into()),
            expires_unix_s: Some(expiry),
            secure: row.get::<_, i64>(5).unwrap_or(0) != 0,
            http_only: row.get::<_, i64>(6).unwrap_or(0) != 0,
            // 0 is also what Firefox stores for a cookie that set no
            // attribute: taken as none, it would be sent with every
            // cross-site request. Left unspecified, the engine treats it as
            // "lax", as a browser of today would.
            same_site: match row.get::<_, i64>(7).unwrap_or(-1) {
                1 => SameSite::Lax,
                2 => SameSite::Strict,
                _ => SameSite::Unspecified,
            },
        };
        if !set.offer(cookie, now_unix_s) {
            break;
        }
    }
    Ok(set)
}

// --------------------------------------------------------------- Chromium --

/// Microseconds between 1601-01-01 (the Chromium epoch) and 1970-01-01.
const CHROMIUM_EPOCH_OFFSET_US: i64 = 11_644_473_600_000_000;

fn chromium_time_to_unix_s(micros: i64) -> Option<i64> {
    if micros <= 0 {
        return None;
    }
    Some((micros - CHROMIUM_EPOCH_OFFSET_US) / 1_000_000)
}

/// What came of trying to read one encrypted value.
#[derive(Debug, PartialEq, Eq)]
enum Decrypted {
    Value(String),
    /// App-bound encryption (`v20`).
    AppBound,
    /// No key, a key that does not fit, or a damaged value.
    Unreadable,
}

/// Decrypts a Chromium cookie value. `plain` is the unencrypted `value`
/// column (used when nothing is encrypted); `encrypted` is the
/// `encrypted_value` column; `key` is the AES key from `Local State`, if it
/// could be read.
fn decrypt_value(
    host: &str,
    plain: &str,
    encrypted: &[u8],
    key: Option<&ring::aead::LessSafeKey>,
) -> Decrypted {
    if encrypted.is_empty() {
        return Decrypted::Value(plain.to_string());
    }
    // Since version 130 the encrypted text starts with the SHA-256 of the
    // cookie's domain, which binds the value to it; the value follows.
    let bound_to_host = |mut bytes: Vec<u8>| -> Option<String> {
        let digest = ring::digest::digest(&ring::digest::SHA256, host.as_bytes());
        let value = match bytes.strip_prefix(digest.as_ref()) {
            Some(rest) => rest.to_vec(),
            None => bytes.clone(),
        };
        bytes.zeroize();
        String::from_utf8(value).ok()
    };
    match &encrypted[..encrypted.len().min(3)] {
        b"v10" | b"v11" => {
            let Some(key) = key else {
                return Decrypted::Unreadable;
            };
            // "v10" + 12-byte nonce + ciphertext + 16-byte tag.
            if encrypted.len() < 3 + 12 + 16 {
                return Decrypted::Unreadable;
            }
            match aes_gcm_open(key, &encrypted[3..15], &encrypted[15..]).and_then(bound_to_host) {
                Some(value) => Decrypted::Value(value),
                None => Decrypted::Unreadable,
            }
        }
        // The key is held by the browser's own elevated service.
        b"v20" => Decrypted::AppBound,
        // A DPAPI blob of its own, as versions before 80 kept every value.
        _ => match dpapi_unwrap(encrypted).and_then(|bytes| bound_to_host(bytes.to_vec())) {
            Some(value) => Decrypted::Value(value),
            None => Decrypted::Unreadable,
        },
    }
}

/// AES-256-GCM decryption: `body` is the ciphertext followed by the 16-byte
/// tag, `nonce` is 12 bytes. `None` unless the tag proves the text genuine.
fn aes_gcm_open(opening: &ring::aead::LessSafeKey, nonce: &[u8], body: &[u8]) -> Option<Vec<u8>> {
    use ring::aead;
    let nonce: [u8; 12] = nonce.try_into().ok()?;
    let mut buffer = Zeroizing::new(body.to_vec());
    let plain = opening
        .open_in_place(
            aead::Nonce::assume_unique_for_key(nonce),
            aead::Aad::empty(),
            &mut buffer,
        )
        .ok()?;
    Some(plain.to_vec())
}

/// Reads cookies from a Chromium `Cookies` database, decrypting each value
/// with `key` (the AES key from `Local State`, if it was read).
/// `now_unix_s` tells expired cookies.
pub(crate) fn read_chromium(
    conn: &Connection,
    key: Option<&[u8; 32]>,
    now_unix_s: i64,
) -> Result<CookieSet, Unusable> {
    super::require_table(conn, "cookies")?;
    // A cookie partitioned per top-level site (CHIPS) names that site.
    let ordinary = if has_column(conn, "cookies", "top_frame_site_key") {
        "top_frame_site_key = ''"
    } else {
        "1"
    };
    let order = if has_column(conn, "cookies", "last_access_utc") {
        "ORDER BY last_access_utc DESC"
    } else {
        ""
    };
    let partitioned: i64 = conn.query_row(
        &format!("SELECT count(*) FROM cookies WHERE NOT ({ordinary})"),
        [],
        |row| row.get(0),
    )?;
    let mut set = CookieSet {
        skipped: partitioned.max(0) as usize,
        ..CookieSet::default()
    };
    // `expires_utc` is microseconds since 1601; `samesite` is -1
    // unspecified, 0 none, 1 lax, 2 strict; `is_persistent` 0 means a
    // session cookie.
    let mut statement = conn.prepare(&format!(
        "SELECT host_key, name, value, encrypted_value, path, expires_utc,
                is_secure, is_httponly, samesite, is_persistent
         FROM cookies WHERE {ordinary} {order} LIMIT ?1"
    ))?;
    // The key, made ready once for every value.
    let opening = key.and_then(|key| {
        ring::aead::UnboundKey::new(&ring::aead::AES_256_GCM, key)
            .ok()
            .map(ring::aead::LessSafeKey::new)
    });
    let mut rows = statement.query([MAX_ROWS as i64 + 1])?;
    let mut seen = 0;
    while let Some(row) = rows.next()? {
        seen += 1;
        if seen > MAX_ROWS {
            set.truncated = true;
            break;
        }
        let (Some(host), Some(name), Some(plain)) = (text(row, 0), text(row, 1), text(row, 2))
        else {
            set.skipped += 1;
            continue;
        };
        let persistent = row.get::<_, i64>(9).unwrap_or(1) != 0;
        let expires = chromium_time_to_unix_s(row.get::<_, i64>(5).unwrap_or(0));
        let expires_unix_s = if persistent { expires } else { None };
        // What would be left out anyway is not decrypted, nor counted as
        // unreadable.
        let probe = Cookie {
            host,
            name,
            value: String::new(),
            path: String::new(),
            expires_unix_s,
            secure: false,
            http_only: false,
            same_site: SameSite::Unspecified,
        };
        if !usable(&probe, now_unix_s) {
            set.skipped += 1;
            continue;
        }
        let Cookie { host, name, .. } = probe;
        let encrypted = row.get::<_, Vec<u8>>(3).unwrap_or_default();
        let value = match decrypt_value(&host, &plain, &encrypted, opening.as_ref()) {
            Decrypted::Value(value) => value,
            Decrypted::AppBound => {
                set.app_bound += 1;
                continue;
            }
            Decrypted::Unreadable => {
                set.unreadable += 1;
                continue;
            }
        };
        let cookie = Cookie {
            host,
            name,
            value,
            path: text(row, 4)
                .filter(|path| path.starts_with('/'))
                .unwrap_or_else(|| "/".into()),
            expires_unix_s,
            secure: row.get::<_, i64>(6).unwrap_or(0) != 0,
            http_only: row.get::<_, i64>(7).unwrap_or(0) != 0,
            same_site: match row.get::<_, i64>(8).unwrap_or(-1) {
                0 => SameSite::None,
                1 => SameSite::Lax,
                2 => SameSite::Strict,
                _ => SameSite::Unspecified,
            },
        };
        if !set.offer(cookie, now_unix_s) {
            break;
        }
    }
    Ok(set)
}

/// The AES key a Chromium `Local State` holds for cookie encryption, read
/// as the current Windows user (the key is wrapped by DPAPI). `None` when
/// the file has no such key, or it cannot be unwrapped (another user, a
/// newer scheme), or this is not Windows. The key is wiped when dropped.
pub fn os_crypt_key(local_state: &[u8]) -> Option<Zeroizing<[u8; 32]>> {
    let value: serde_json::Value = serde_json::from_slice(local_state).ok()?;
    let encoded = value.get("os_crypt")?.get("encrypted_key")?.as_str()?;
    use base64::Engine as _;
    let wrapped = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .ok()?;
    // The key is prefixed with "DPAPI"; the rest is a DPAPI blob.
    let blob = wrapped.strip_prefix(b"DPAPI")?;
    let unwrapped = dpapi_unwrap(blob)?;
    let mut key = Zeroizing::new([0u8; 32]);
    if unwrapped.len() != key.len() {
        return None;
    }
    key.copy_from_slice(&unwrapped);
    Some(key)
}

fn dpapi_unwrap(blob: &[u8]) -> Option<Zeroizing<Vec<u8>>> {
    crate::security::vault::unprotect_foreign(blob).map(Zeroizing::new)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::params;

    /// "Now" in the tests: 2026-01-01.
    const NOW: i64 = 1_767_225_600;

    fn firefox_db() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE moz_cookies (
                id INTEGER PRIMARY KEY, originAttributes TEXT NOT NULL DEFAULT '',
                host TEXT, name TEXT, value TEXT, path TEXT, expiry INTEGER,
                lastAccessed INTEGER DEFAULT 0, isSecure INTEGER, isHttpOnly INTEGER,
                sameSite INTEGER);",
        )
        .unwrap();
        conn
    }

    #[test]
    fn firefox_cookies_read_in_the_clear() {
        let conn = firefox_db();
        conn.execute(
            "INSERT INTO moz_cookies (host, name, value, path, expiry, isSecure, isHttpOnly, sameSite)
             VALUES ('.example.com','SID','secret','/',2000000000,1,1,2),
                    ('shop.example','cart','a=1','/',2000000000000,0,0,1),
                    ('news.example','pref','x','/',2000000000,1,0,0),
                    ('','bad','x','/',2000000000,0,0,0)",
            [],
        )
        .unwrap();
        let set = read_firefox(&conn, NOW).unwrap();
        assert_eq!(set.skipped, 1, "the row with no host");
        assert_eq!(set.cookies.len(), 3);
        let find = |name: &str| set.cookies.iter().find(|c| c.name == name).unwrap();
        let sid = find("SID");
        assert_eq!(
            (sid.host.as_str(), sid.value.as_str()),
            (".example.com", "secret")
        );
        assert_eq!(sid.expires_unix_s, Some(2_000_000_000));
        assert!(sid.secure && sid.http_only);
        assert_eq!(sid.same_site, SameSite::Strict);
        // Newer versions keep the expiry in milliseconds.
        assert_eq!(find("cart").expires_unix_s, Some(2_000_000_000));
        assert_eq!(find("cart").same_site, SameSite::Lax);
        // 0 is also "no attribute": not taken as "none".
        assert_eq!(find("pref").same_site, SameSite::Unspecified);
    }

    #[test]
    fn containers_partitions_expired_and_own_addresses_are_left_out() {
        let conn = firefox_db();
        conn.execute(
            "INSERT INTO moz_cookies (originAttributes, host, name, value, path, expiry, isSecure, isHttpOnly, sameSite)
             VALUES ('','.example.com','SID','keep','/',2000000000,1,1,1),
                    ('^userContextId=2','.example.com','SID','work-identity','/',2000000000,1,1,1),
                    ('^partitionKey=%28https%2Csite.example%29','.tracker.example','id','p','/',2000000000,1,0,0),
                    ('','old.example','gone','x','/',1000000000,0,0,1),
                    ('','zero.example','none','x','/',0,0,0,1),
                    ('','velocity-internal.localhost','x','y','/',2000000000,1,0,1),
                    ('','big.example','huge',?1,'/',2000000000,1,0,1)",
            params!["x".repeat(5000)],
        )
        .unwrap();
        let set = read_firefox(&conn, NOW).unwrap();
        assert_eq!(set.cookies.len(), 1);
        assert_eq!(set.cookies[0].value, "keep");
        assert_eq!(set.skipped, 6);
        assert!(!set.truncated);
    }

    fn seal_v10(key: &[u8; 32], nonce: &[u8; 12], value: &[u8]) -> Vec<u8> {
        crate::migration::testkit::seal_v10(key, nonce, value)
    }

    fn chromium_db() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE cookies (
                host_key TEXT, top_frame_site_key TEXT NOT NULL DEFAULT '', name TEXT,
                value TEXT, encrypted_value BLOB, path TEXT, expires_utc INTEGER,
                is_secure INTEGER, is_httponly INTEGER, last_access_utc INTEGER DEFAULT 0,
                samesite INTEGER, is_persistent INTEGER);",
        )
        .unwrap();
        conn
    }

    fn chromium_time(unix_s: i64) -> i64 {
        unix_s * 1_000_000 + CHROMIUM_EPOCH_OFFSET_US
    }

    #[test]
    fn chromium_cookies_decrypt_with_the_key_and_app_bound_is_counted() {
        let key = [7u8; 32];
        let conn = chromium_db();
        let sealed = seal_v10(&key, &[3u8; 12], b"the-session-value");
        let app_bound = b"v20\x00\x01\x02 cannot be read".to_vec();
        conn.execute(
            "INSERT INTO cookies
                (host_key,name,value,encrypted_value,path,expires_utc,is_secure,is_httponly,samesite,is_persistent)
             VALUES
                ('.example.com','SID','',?1,'/',?3,1,1,2,1),
                ('.example.com','APP','',?2,'/',0,0,0,-1,0),
                ('plain.example','p','openvalue',X'','/',0,0,0,0,0),
                ('nohost','','',X'','/',0,0,0,0,0)",
            params![sealed, app_bound, chromium_time(2_000_000_000)],
        )
        .unwrap();

        // With the key: the v10 cookie decrypts, v20 is counted, the
        // plaintext session cookie is taken, the nameless one is skipped.
        let set = read_chromium(&conn, Some(&key), NOW).unwrap();
        assert_eq!((set.app_bound, set.unreadable, set.skipped), (1, 0, 1));
        assert_eq!(set.cookies.len(), 2);
        let sid = set.cookies.iter().find(|c| c.name == "SID").unwrap();
        assert_eq!(sid.value, "the-session-value");
        assert_eq!(sid.expires_unix_s, Some(2_000_000_000));
        let plain = set.cookies.iter().find(|c| c.name == "p").unwrap();
        assert_eq!(plain.value, "openvalue");
        assert_eq!(plain.expires_unix_s, None, "a session cookie");

        // Without the key the encrypted one cannot be read; plaintext still
        // comes through.
        let set = read_chromium(&conn, None, NOW).unwrap();
        assert_eq!((set.app_bound, set.unreadable), (1, 1));
        assert_eq!(set.cookies.len(), 1);
    }

    #[test]
    fn values_bound_to_their_domain_lose_the_binding_only_if_it_matches() {
        let key = [5u8; 32];
        let conn = chromium_db();
        let digest = ring::digest::digest(&ring::digest::SHA256, b".example.com");
        let mut bound = digest.as_ref().to_vec();
        bound.extend_from_slice(b"token-123");
        let other = ring::digest::digest(&ring::digest::SHA256, b".other.example");
        let mut foreign = other.as_ref().to_vec();
        foreign.extend_from_slice(b"token-456");
        conn.execute(
            "INSERT INTO cookies
                (host_key,name,value,encrypted_value,path,expires_utc,is_secure,is_httponly,samesite,is_persistent)
             VALUES ('.example.com','SID','',?1,'/',0,1,1,1,0),
                    ('.example.com','MOVED','',?2,'/',0,1,1,1,0)",
            params![
                seal_v10(&key, &[4u8; 12], &bound),
                seal_v10(&key, &[6u8; 12], &foreign)
            ],
        )
        .unwrap();
        let set = read_chromium(&conn, Some(&key), NOW).unwrap();
        assert_eq!(
            set.cookies.iter().find(|c| c.name == "SID").unwrap().value,
            "token-123"
        );
        // Bound to another domain: the hash is not this one's, so nothing is
        // stripped - and the bytes are not text, so the cookie is left out.
        assert!(set.cookies.iter().all(|c| c.name != "MOVED"));
        assert_eq!(set.unreadable, 1);
    }

    #[test]
    fn a_wrong_key_does_not_pass_a_garbage_value() {
        let conn = chromium_db();
        conn.execute(
            "INSERT INTO cookies
                (host_key,name,value,encrypted_value,path,expires_utc,is_secure,is_httponly,samesite,is_persistent)
             VALUES ('.example.com','SID','',?1,'/',0,0,0,0,0)",
            params![seal_v10(&[1u8; 32], &[9u8; 12], b"value")],
        )
        .unwrap();
        let set = read_chromium(&conn, Some(&[2u8; 32]), NOW).unwrap();
        assert_eq!(set.cookies.len(), 0);
        assert_eq!(set.unreadable, 1);
    }

    #[test]
    fn partitioned_expired_and_blob_valued_chromium_cookies_are_left_out() {
        let conn = chromium_db();
        conn.execute(
            "INSERT INTO cookies
                (host_key,top_frame_site_key,name,value,encrypted_value,path,expires_utc,is_secure,is_httponly,samesite,is_persistent)
             VALUES ('.example.com','','keep','v',X'','/',?1,1,1,1,1),
                    ('.tracker.example','https://site.example','id','v',X'','/',?1,1,0,0,1),
                    ('.example.com','','old','v',X'','/',?2,1,1,1,1),
                    ('.example.com','','blob',X'00FF',X'','/',?1,1,1,1,1)",
            params![chromium_time(2_000_000_000), chromium_time(1_000_000_000)],
        )
        .unwrap();
        let set = read_chromium(&conn, None, NOW).unwrap();
        assert_eq!(set.cookies.len(), 1);
        assert_eq!(set.cookies[0].name, "keep");
        assert_eq!(set.skipped, 3);
    }

    #[test]
    fn the_limit_counts_cookies_taken_newest_first() {
        let conn = chromium_db();
        conn.execute_batch("BEGIN").unwrap();
        // Rows that cannot be read do not use up the limit.
        for index in 0..100 {
            conn.execute(
                "INSERT INTO cookies
                    (host_key,name,value,encrypted_value,path,expires_utc,is_secure,is_httponly,last_access_utc,samesite,is_persistent)
                 VALUES ('.app.example',?1,'',X'763230AA','/',0,0,0,?2,1,0)",
                params![format!("a{index}"), 10_000_000 + index],
            )
            .unwrap();
        }
        for index in 0..(MAX_COOKIES + 5) {
            conn.execute(
                "INSERT INTO cookies
                    (host_key,name,value,encrypted_value,path,expires_utc,is_secure,is_httponly,last_access_utc,samesite,is_persistent)
                 VALUES ('.example.com',?1,'v',X'','/',0,0,0,?2,1,0)",
                params![format!("c{index}"), index as i64],
            )
            .unwrap();
        }
        conn.execute_batch("COMMIT").unwrap();
        let set = read_chromium(&conn, None, NOW).unwrap();
        assert_eq!(set.cookies.len(), MAX_COOKIES);
        assert!(set.truncated);
        assert_eq!(set.app_bound, 100);
        // The most recently used are the ones kept.
        let newest = format!("c{}", MAX_COOKIES + 4);
        assert!(set.cookies.iter().any(|c| c.name == newest));
        assert!(set.cookies.iter().all(|c| c.name != "c0"));
    }

    #[test]
    fn what_would_be_left_out_is_not_counted_as_unreadable() {
        let conn = chromium_db();
        conn.execute(
            "INSERT INTO cookies
                (host_key,name,value,encrypted_value,path,expires_utc,is_secure,is_httponly,samesite,is_persistent)
             VALUES ('.example.com','old','',X'763230AA','/',?1,1,1,1,1),
                    ('app.localhost','own','',X'763230AA','/',0,1,1,1,0),
                    ('.example.com','live','',X'763230AA','/',?2,1,1,1,1)",
            params![chromium_time(1_000_000_000), chromium_time(2_000_000_000)],
        )
        .unwrap();
        let set = read_chromium(&conn, None, NOW).unwrap();
        assert_eq!((set.skipped, set.app_bound, set.unreadable), (2, 1, 0));
    }

    #[test]
    fn the_os_crypt_key_needs_the_dpapi_prefix() {
        assert!(os_crypt_key(b"not json").is_none());
        assert!(os_crypt_key(br#"{"os_crypt":{}}"#).is_none());
        // A key without the prefix is not unwrapped.
        assert!(os_crypt_key(br#"{"os_crypt":{"encrypted_key":"AAAA"}}"#).is_none());
    }

    /// On Windows, a key wrapped by DPAPI for this user, as Chromium wraps
    /// it, comes back out.
    #[cfg(windows)]
    #[test]
    fn a_key_wrapped_for_this_user_is_unwrapped() {
        use base64::Engine as _;
        let key = [42u8; 32];
        let wrapped = crate::security::vault::protect_foreign(&key).unwrap();
        let mut prefixed = b"DPAPI".to_vec();
        prefixed.extend_from_slice(&wrapped);
        let local_state = serde_json::json!({
            "os_crypt": {
                "encrypted_key": base64::engine::general_purpose::STANDARD.encode(prefixed)
            }
        });
        let unwrapped = os_crypt_key(local_state.to_string().as_bytes()).unwrap();
        assert_eq!(*unwrapped, key);
    }

    #[test]
    fn parse_import_file_reads_cookie_editor_json_shapes() {
        let future = NOW + 86_400;
        let past = NOW - 86_400;
        let input = format!(
            "\u{FEFF}[
                {{\"domain\":\".google.com\",\"name\":\"SID\",\"value\":\"g-sid\",\"path\":\"/\",\"secure\":true,\"httpOnly\":true,\"hostOnly\":false,\"sameSite\":\"lax\",\"expirationDate\":{future}.5}},
                {{\"domain\":\"accounts.google.com\",\"name\":\"__Host-GAPS\",\"value\":\"gap\",\"path\":\"/\",\"secure\":true,\"httpOnly\":true,\"hostOnly\":true,\"sameSite\":\"unspecified\",\"session\":true}},
                {{\"domain\":\"yandex.ru\",\"name\":\"Session_id\",\"value\":\"y-sess\",\"path\":\"/\",\"secure\":true,\"httpOnly\":true,\"hostOnly\":false,\"sameSite\":\"no_restriction\",\"expirationDate\":{ms}}},
                {{\"domain\":\".example.com\",\"name\":\"old\",\"value\":\"v\",\"expirationDate\":{past}}},
                {{\"domain\":\".example.com\",\"name\":\"chip\",\"value\":\"v\",\"partitionKey\":{{\"topLevelSite\":\"https://site.example\"}}}},
                {{\"domain\":\"localhost\",\"name\":\"own\",\"value\":\"v\"}}
            ]",
            ms = future * 1000
        );
        let set = parse_import_file(input.as_bytes(), NOW).unwrap();
        assert_eq!(set.cookies.len(), 3);
        assert_eq!(set.skipped, 3);
        assert_eq!(set.cookies[0].host, ".google.com");
        assert_eq!(set.cookies[0].same_site, SameSite::Lax);
        assert_eq!(set.cookies[0].expires_unix_s, Some(future));
        assert_eq!(set.cookies[1].host, "accounts.google.com");
        assert_eq!(set.cookies[1].expires_unix_s, None);
        assert_eq!(set.cookies[2].host, ".yandex.ru");
        assert_eq!(set.cookies[2].same_site, SameSite::None);
        assert_eq!(set.cookies[2].expires_unix_s, Some(future));

        // MV3 partitionKey with null topLevelSite must not be treated as partitioned.
        let mv3 = format!(
            r#"[{{"domain":".yandex.ru","name":"yandexuid","value":"u1","partitionKey":{{"topLevelSite":null,"hasCrossSiteAncestor":false}},"expirationDate":"{future}"}}]"#
        );
        let mv3_set = parse_import_file(mv3.as_bytes(), NOW).unwrap();
        assert_eq!(mv3_set.cookies.len(), 1);
        assert_eq!(mv3_set.skipped, 0);
        assert_eq!(mv3_set.cookies[0].expires_unix_s, Some(future));
    }

    #[test]
    fn parse_import_file_reads_netscape_cookies_txt_and_rejects_garbage() {
        let future = NOW + 3600;
        let past = NOW - 10;
        let txt = format!(
            "# Netscape HTTP Cookie File\n\
             #HttpOnly_.yandex.ru\tTRUE\t/\tTRUE\t{future}\tSession_id\tabc\n\
             accounts.google.com\tFALSE\t/\tTRUE\t0\t__Host-1\tsess\n\
             .expired.example\tTRUE\t/\tFALSE\t{past}\told\t1\n\
             not-enough-columns\n"
        );
        let set = parse_import_file(txt.as_bytes(), NOW).unwrap();
        assert_eq!(set.cookies.len(), 2);
        assert_eq!(set.skipped, 2);
        assert!(set.cookies[0].http_only);
        assert_eq!(set.cookies[0].host, ".yandex.ru");
        assert!(!set.cookies[1].http_only);
        assert_eq!(set.cookies[1].expires_unix_s, None);

        // Object wrapper also accepted, while non-cookie JSON / plain text / >2MB rejected.
        let wrapped = br#"{"cookies":[]}"#;
        assert_eq!(parse_import_file(wrapped, NOW).unwrap().cookies.len(), 0);
        assert_eq!(
            parse_import_file(br#"[{"url":"https://a.example"}]"#, NOW),
            Err(CookieFileError::Malformed)
        );
        assert_eq!(
            parse_import_file(b"just some random text", NOW),
            Err(CookieFileError::Malformed)
        );
        let big = vec![b'a'; crate::security::ipc::MAX_MESSAGE_BYTES + 1];
        assert_eq!(parse_import_file(&big, NOW), Err(CookieFileError::TooLarge));
    }
}
