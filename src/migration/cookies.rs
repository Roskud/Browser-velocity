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

#[cfg(any(shell, test))]
use std::collections::HashMap;
use std::collections::HashSet;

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

/// Why a candidate cookie row could not be imported.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SkipReason {
    Expired,
    #[cfg(any(shell, test))]
    Partitioned,
    Malformed,
}

/// The cookies of one profile, with what could not be used.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CookieSet {
    pub cookies: Vec<Cookie>,
    /// Total rows that were not usable across all skip reasons below.
    pub skipped: usize,
    /// Rows skipped because they were already expired.
    pub expired: usize,
    /// Rows skipped because they belong to a Firefox container or Chromium
    /// top-level site partition (CHIPS).
    pub partitioned: usize,
    /// Rows skipped because they had damaged/unsupported structure, non-UTF-8
    /// payload, oversized value, `localhost` host, or invalid `__Host-` attrs.
    pub malformed: usize,
    /// Duplicate `(host, name, path)` cookies deduplicated within this source.
    pub duplicates: usize,
    /// Cookies under app-bound encryption: only their own browser can read
    /// them.
    pub app_bound: usize,
    /// Cookies whose value did not decrypt (no key, another user's key, a
    /// damaged value).
    pub unreadable: usize,
    /// Total entries examined in this source.
    pub total: usize,
    /// The profile had more than [`MAX_COOKIES`]; the rest was left.
    pub truncated: bool,
}

impl CookieSet {
    fn skip(&mut self, reason: SkipReason) {
        self.skipped += 1;
        match reason {
            SkipReason::Expired => self.expired += 1,
            #[cfg(any(shell, test))]
            SkipReason::Partitioned => self.partitioned += 1,
            SkipReason::Malformed => self.malformed += 1,
        }
    }

    fn dedup_key(cookie: &Cookie) -> (String, String, String) {
        let path = if cookie.path.starts_with('/') {
            cookie.path.clone()
        } else {
            "/".to_string()
        };
        (cookie.host.to_ascii_lowercase(), cookie.name.clone(), path)
    }

    /// Takes `cookie` if it is valid and not already present in `seen`
    /// (keeping the first seen entry, e.g. most recently used in SQLite).
    fn offer_first(
        &mut self,
        mut cookie: Cookie,
        now_unix_s: i64,
        seen: &mut HashSet<(String, String, String)>,
    ) -> bool {
        if let Err(reason) = usable_reason(&cookie, now_unix_s) {
            cookie.value.zeroize();
            self.skip(reason);
            return true;
        }
        let key = Self::dedup_key(&cookie);
        if !seen.insert(key) {
            cookie.value.zeroize();
            self.duplicates += 1;
            return true;
        }
        if self.cookies.len() >= MAX_COOKIES {
            cookie.value.zeroize();
            self.truncated = true;
            return false;
        }
        self.cookies.push(cookie);
        true
    }

    /// Takes `cookie` from an exported file, replacing an earlier entry with
    /// the same `(host, name, path)` so duplicates are never queued twice.
    #[cfg(any(shell, test))]
    fn offer_replacing(
        &mut self,
        mut cookie: Cookie,
        now_unix_s: i64,
        seen: &mut HashMap<(String, String, String), usize>,
    ) -> bool {
        if let Err(reason) = usable_reason(&cookie, now_unix_s) {
            cookie.value.zeroize();
            self.skip(reason);
            return true;
        }
        let key = Self::dedup_key(&cookie);
        if let Some(&idx) = seen.get(&key) {
            self.cookies[idx].value.zeroize();
            self.cookies[idx] = cookie;
            self.duplicates += 1;
            return true;
        }
        if self.cookies.len() >= MAX_COOKIES {
            cookie.value.zeroize();
            self.truncated = true;
            return false;
        }
        let idx = self.cookies.len();
        seen.insert(key, idx);
        self.cookies.push(cookie);
        true
    }

    fn finalize(&mut self) {
        self.total =
            self.cookies.len() + self.duplicates + self.app_bound + self.unreadable + self.skipped;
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
    let mut seen: HashMap<(String, String, String), usize> = HashMap::new();
    let mut cookie_shaped = 0usize;
    for entry in items {
        let Some(obj) = entry.as_object() else {
            set.skip(SkipReason::Malformed);
            continue;
        };
        let Some(domain) = obj.get("domain").and_then(Value::as_str) else {
            set.skip(SkipReason::Malformed);
            continue;
        };
        let Some(name) = obj.get("name").and_then(Value::as_str) else {
            set.skip(SkipReason::Malformed);
            continue;
        };
        cookie_shaped += 1;

        let val_str = match obj.get("value") {
            Some(Value::String(s)) => s.as_str(),
            None | Some(Value::Null) => "",
            Some(_) => {
                set.skip(SkipReason::Malformed);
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
                set.skip(SkipReason::Partitioned);
                continue;
            }
        }
        let session = obj.get("session").and_then(Value::as_bool) == Some(true);
        let expires_unix_s = if session {
            None
        } else {
            match obj.get("expirationDate").or_else(|| obj.get("expires")) {
                None | Some(Value::Null) => None,
                Some(v) => match parse_expiration_value(v) {
                    Ok(exp) => exp,
                    Err(()) => {
                        set.skip(SkipReason::Malformed);
                        continue;
                    }
                },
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

        let same_site = match obj.get("sameSite").and_then(Value::as_str) {
            Some(s)
                if s.eq_ignore_ascii_case("none") || s.eq_ignore_ascii_case("no_restriction") =>
            {
                SameSite::None
            }
            Some(s) if s.eq_ignore_ascii_case("lax") => SameSite::Lax,
            Some(s) if s.eq_ignore_ascii_case("strict") => SameSite::Strict,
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
        if !set.offer_replacing(cookie, now_unix_s, &mut seen) {
            break;
        }
    }
    if !items.is_empty() && cookie_shaped == 0 {
        return Err(CookieFileError::Malformed);
    }
    set.finalize();
    Ok(set)
}

/// Parses an exported JSON expiration timestamp: float/int Unix seconds or ms,
/// numeric string, or ISO-8601 UTC/offset string (`2028-01-01T00:00:00Z`).
#[cfg(any(shell, test))]
fn parse_expiration_value(v: &serde_json::Value) -> Result<Option<i64>, ()> {
    if let Some(mut num) = v
        .as_f64()
        .or_else(|| v.as_str().and_then(|s| s.trim().parse::<f64>().ok()))
    {
        if !num.is_finite() {
            return Err(());
        }
        if num <= 0.0 {
            return Ok(None);
        }
        if num > 1_000_000_000_000.0 {
            num /= 1000.0;
        }
        return Ok(Some((num.min(i64::MAX as f64)).floor() as i64));
    }
    if let Some(s) = v.as_str() {
        if let Some(ts) = parse_iso_unix_s(s.trim()) {
            return Ok((ts > 0).then_some(ts));
        }
    }
    Err(())
}

/// Minimal RFC3339 date-time parser (`YYYY-MM-DDTHH:MM:SS(.frac)?(Z|±HH:MM)`).
#[cfg(any(shell, test))]
fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if (year % 4 == 0 && year % 100 != 0) || year % 400 == 0 => 29,
        2 => 28,
        _ => 0,
    }
}

#[cfg(any(shell, test))]
fn parse_iso_unix_s(s: &str) -> Option<i64> {
    fn parse_ascii_digits(part: &str) -> Option<i64> {
        if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        part.parse().ok()
    }
    let (date, rest) = s.split_once(['T', 't'])?;
    let mut d = date.split('-');
    let (year, month, day): (i64, i64, i64) = (
        parse_ascii_digits(d.next()?)?,
        parse_ascii_digits(d.next()?)?,
        parse_ascii_digits(d.next()?)?,
    );
    if d.next().is_some()
        || !(1..=9999).contains(&year)
        || !(1..=12).contains(&month)
        || !(1..=days_in_month(year, month)).contains(&day)
    {
        return None;
    }
    let (time_part, offset_s) = if let Some(t) = rest.strip_suffix(['Z', 'z']) {
        (t, 0i64)
    } else {
        let pos = rest.rfind(['+', '-'])?;
        let (t, off) = rest.split_at(pos);
        let sign = if off.starts_with('+') { 1i64 } else { -1i64 };
        let (hh, mm) = off[1..].split_once(':')?;
        let (h, m): (i64, i64) = (parse_ascii_digits(hh)?, parse_ascii_digits(mm)?);
        if !(0..=23).contains(&h) || !(0..=59).contains(&m) {
            return None;
        }
        (t, sign * (h * 3600 + m * 60))
    };
    let time_hms = time_part.split('.').next()?;
    let mut t = time_hms.split(':');
    let (hour, min, sec): (i64, i64, i64) = (
        parse_ascii_digits(t.next()?)?,
        parse_ascii_digits(t.next()?)?,
        parse_ascii_digits(t.next()?)?,
    );
    if t.next().is_some()
        || !(0..=23).contains(&hour)
        || !(0..=59).contains(&min)
        || !(0..=60).contains(&sec)
    {
        return None;
    }
    // Howard Hinnant's civil-to-days conversion (days since 1970-01-01).
    let y = year - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    Some(days * 86_400 + hour * 3600 + min * 60 + sec - offset_s)
}

#[cfg(any(shell, test))]
fn contains_ascii_ci(haystack: &str, needle: &str) -> bool {
    let h = haystack.as_bytes();
    let n = needle.as_bytes();
    n.is_empty() || (n.len() <= h.len() && h.windows(n.len()).any(|w| w.eq_ignore_ascii_case(n)))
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
    let mut seen: HashMap<(String, String, String), usize> = HashMap::new();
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
            if contains_ascii_ci(line, "netscape") || contains_ascii_ci(line, "http cookie file") {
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
        if exp < 0 {
            set.skip(SkipReason::Expired);
            continue;
        }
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
        if !set.offer_replacing(cookie, now_unix_s, &mut seen) {
            break;
        }
    }
    if parsed_rows == 0 && !saw_header {
        return Err(CookieFileError::Malformed);
    }
    for _ in 0..bad_rows {
        set.skip(SkipReason::Malformed);
    }
    set.finalize();
    Ok(set)
}

/// Checks whether a cookie can be handed to the engine and classifies why not.
fn usable_reason(cookie: &Cookie, now_unix_s: i64) -> Result<(), SkipReason> {
    let host = cookie.host.trim_start_matches('.').to_ascii_lowercase();
    if host.is_empty()
        || cookie.name.is_empty()
        || cookie.name.len() + cookie.value.len() > MAX_COOKIE_BYTES
        || cookie.host.chars().any(|c| c.is_control() || c.is_ascii_whitespace())
        || cookie.name.chars().any(|c| c.is_control() || c.is_ascii_whitespace())
        || cookie.value.chars().any(char::is_control)
        || cookie.path.chars().any(char::is_control)
        // The browser's own documents live under "*.localhost".
        || host == "localhost"
        || host.ends_with(".localhost")
    {
        return Err(SkipReason::Malformed);
    }
    if cookie.name.starts_with("__Host-")
        && (!cookie.secure || cookie.path != "/" || cookie.host.starts_with('.'))
    {
        return Err(SkipReason::Malformed);
    }
    // An expired cookie would only delete the current one.
    if cookie
        .expires_unix_s
        .is_some_and(|expires| expires <= now_unix_s)
    {
        return Err(SkipReason::Expired);
    }
    Ok(())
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
        rusqlite::types::ValueRef::Text(bytes) => {
            std::str::from_utf8(bytes).ok().map(str::to_owned)
        }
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
    let partitioned_count = partitioned.max(0) as usize;
    let mut set = CookieSet {
        skipped: partitioned_count,
        partitioned: partitioned_count,
        ..CookieSet::default()
    };
    let mut seen: HashSet<(String, String, String)> = HashSet::new();
    let mut statement = conn.prepare(&format!(
        "SELECT host, name, value, path, expiry, isSecure, isHttpOnly, sameSite
         FROM moz_cookies WHERE {ordinary} {order} LIMIT ?1"
    ))?;
    let mut rows = statement.query([MAX_ROWS as i64 + 1])?;
    let mut seen_rows = 0;
    while let Some(row) = rows.next()? {
        seen_rows += 1;
        if seen_rows > MAX_ROWS {
            set.truncated = true;
            break;
        }
        let (Some(host), Some(name), Some(value)) = (text(row, 0), text(row, 1), text(row, 2))
        else {
            set.skip(SkipReason::Malformed);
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
            set.skip(SkipReason::Expired);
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
        if !set.offer_first(cookie, now_unix_s, &mut seen) {
            break;
        }
    }
    set.finalize();
    Ok(set)
}

// --------------------------------------------------------------- Chromium --

/// Microseconds between 1601-01-01 (the Chromium epoch) and 1970-01-01.
const CHROMIUM_EPOCH_OFFSET_US: i64 = 11_644_473_600_000_000;

fn chromium_time_to_unix_s(micros: i64) -> Option<i64> {
    if micros <= 0 {
        return None;
    }
    Some(micros.saturating_sub(CHROMIUM_EPOCH_OFFSET_US) / 1_000_000)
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

/// Strips Chromium 130+ SHA-256(`host`) domain binding in place and
/// converts the remaining cookie value to UTF-8 without unzeroized copies.
fn strip_domain_binding(host: &str, mut bytes: Zeroizing<Vec<u8>>) -> Option<String> {
    // Since version 130 the encrypted text starts with the SHA-256 of the
    // cookie's domain, which binds the value to it; the value follows.
    let digest = ring::digest::digest(&ring::digest::SHA256, host.as_bytes());
    if bytes.starts_with(digest.as_ref()) {
        let prefix = digest.as_ref().len();
        let remain = bytes.len() - prefix;
        bytes.copy_within(prefix.., 0);
        bytes[remain..].zeroize();
        bytes.truncate(remain);
    }
    match String::from_utf8(std::mem::take(&mut *bytes)) {
        Ok(text) => Some(text),
        Err(err) => {
            let mut raw = err.into_bytes();
            raw.zeroize();
            None
        }
    }
}

/// Shared AES-256-GCM decryption for versioned Chromium blobs (`v10`/`v11`/`v20`):
/// 3-byte version prefix + 12-byte nonce + ciphertext + 16-byte GCM tag.
fn decrypt_versioned_aes_gcm(
    host: &str,
    encrypted: &[u8],
    key: &ring::aead::LessSafeKey,
) -> Option<String> {
    if encrypted.len() < 3 + 12 + 16 {
        return None;
    }
    aes_gcm_open(key, &encrypted[3..15], &encrypted[15..])
        .and_then(|bytes| strip_domain_binding(host, bytes))
}

/// Decrypts a Chromium `v20` (App-Bound Encryption) cookie blob when an
/// unwrapped 32-byte key is supplied (used for structural/cryptographic unit
/// verification; Chrome/Edge 127+ elevation services block external callers
/// from obtaining this key outside the signed browser executable).
#[cfg(test)]
fn decrypt_v20_with_key(host: &str, encrypted: &[u8], key: &[u8; 32]) -> Decrypted {
    if !encrypted.starts_with(b"v20") {
        return Decrypted::Unreadable;
    }
    let Ok(unbound) = ring::aead::UnboundKey::new(&ring::aead::AES_256_GCM, key) else {
        return Decrypted::Unreadable;
    };
    let opening = ring::aead::LessSafeKey::new(unbound);
    match decrypt_versioned_aes_gcm(host, encrypted, &opening) {
        Some(value) => Decrypted::Value(value),
        None => Decrypted::Unreadable,
    }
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
    match &encrypted[..encrypted.len().min(3)] {
        b"v10" | b"v11" => {
            let Some(key) = key else {
                return Decrypted::Unreadable;
            };
            match decrypt_versioned_aes_gcm(host, encrypted, key) {
                Some(value) => Decrypted::Value(value),
                None => Decrypted::Unreadable,
            }
        }
        // The key is held by the browser's own elevated service (IElevator)
        // with caller-path validation; external processes cannot unwrap it
        // legally.
        b"v20" => Decrypted::AppBound,
        // A DPAPI blob of its own, as versions before 80 kept every value.
        _ => match dpapi_unwrap(encrypted).and_then(|bytes| strip_domain_binding(host, bytes)) {
            Some(value) => Decrypted::Value(value),
            None => Decrypted::Unreadable,
        },
    }
}

/// AES-256-GCM decryption: `body` is the ciphertext followed by the 16-byte
/// tag, `nonce` is 12 bytes. `None` unless the tag proves the text genuine.
fn aes_gcm_open(
    opening: &ring::aead::LessSafeKey,
    nonce: &[u8],
    body: &[u8],
) -> Option<Zeroizing<Vec<u8>>> {
    use ring::aead;
    let nonce: [u8; 12] = nonce.try_into().ok()?;
    let mut buffer = Zeroizing::new(body.to_vec());
    let plain_len = opening
        .open_in_place(
            aead::Nonce::assume_unique_for_key(nonce),
            aead::Aad::empty(),
            &mut buffer,
        )
        .ok()?
        .len();
    buffer[plain_len..].zeroize();
    buffer.truncate(plain_len);
    Some(buffer)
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
    let partitioned_count = partitioned.max(0) as usize;
    let mut set = CookieSet {
        skipped: partitioned_count,
        partitioned: partitioned_count,
        ..CookieSet::default()
    };
    let mut seen: HashSet<(String, String, String)> = HashSet::new();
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
    let mut seen_rows = 0;
    while let Some(row) = rows.next()? {
        seen_rows += 1;
        if seen_rows > MAX_ROWS {
            set.truncated = true;
            break;
        }
        let (Some(host), Some(name), Some(plain)) = (text(row, 0), text(row, 1), text(row, 2))
        else {
            set.skip(SkipReason::Malformed);
            continue;
        };
        let path = text(row, 4)
            .filter(|path| path.starts_with('/'))
            .unwrap_or_else(|| "/".into());
        let secure = row.get::<_, i64>(6).unwrap_or(0) != 0;
        let persistent = row.get::<_, i64>(9).unwrap_or(1) != 0;
        let expires = chromium_time_to_unix_s(row.get::<_, i64>(5).unwrap_or(0));
        let expires_unix_s = if persistent { expires } else { None };
        // What would be left out anyway is not decrypted, nor counted as
        // unreadable.
        let probe = Cookie {
            host,
            name,
            value: String::new(),
            path,
            expires_unix_s,
            secure,
            http_only: false,
            same_site: SameSite::Unspecified,
        };
        if let Err(reason) = usable_reason(&probe, now_unix_s) {
            set.skip(reason);
            continue;
        }
        let Cookie {
            host, name, path, ..
        } = probe;
        let encrypted = match row.get_ref(3) {
            Ok(rusqlite::types::ValueRef::Blob(bytes)) => bytes,
            _ => &[],
        };
        let value = match decrypt_value(&host, &plain, encrypted, opening.as_ref()) {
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
            path,
            expires_unix_s,
            secure,
            http_only: row.get::<_, i64>(7).unwrap_or(0) != 0,
            same_site: match row.get::<_, i64>(8).unwrap_or(-1) {
                0 => SameSite::None,
                1 => SameSite::Lax,
                2 => SameSite::Strict,
                _ => SameSite::Unspecified,
            },
        };
        if !set.offer_first(cookie, now_unix_s, &mut seen) {
            break;
        }
    }
    set.finalize();
    Ok(set)
}

/// Summary of the encryption metadata stored in Chromium `Local State`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LocalStateKeys {
    pub has_dpapi_v10_key: bool,
    pub has_app_bound_key: bool,
    /// Raw decoded `APPB`-prefixed payload from `os_crypt.app_bound_encrypted_key`,
    /// when valid Base64 with an `"APPB"` header.
    pub app_bound_payload_len: usize,
}

/// Inspects `Local State` JSON for legacy DPAPI (`os_crypt.encrypted_key`) and
/// App-Bound Encryption (`os_crypt.app_bound_encrypted_key` starting with `APPB`).
pub fn inspect_local_state(local_state: &[u8]) -> Option<LocalStateKeys> {
    use base64::Engine as _;
    let value: serde_json::Value = serde_json::from_slice(local_state).ok()?;
    let os_crypt = value.get("os_crypt")?;
    let has_dpapi_v10_key = os_crypt
        .get("encrypted_key")
        .and_then(serde_json::Value::as_str)
        .and_then(|s| base64::engine::general_purpose::STANDARD.decode(s).ok())
        .is_some_and(|raw| raw.starts_with(b"DPAPI"));
    let app_bound_blob = os_crypt
        .get("app_bound_encrypted_key")
        .and_then(serde_json::Value::as_str)
        .and_then(|s| base64::engine::general_purpose::STANDARD.decode(s).ok())
        .filter(|raw| raw.starts_with(b"APPB"));
    Some(LocalStateKeys {
        has_dpapi_v10_key,
        has_app_bound_key: app_bound_blob.is_some(),
        app_bound_payload_len: app_bound_blob.map_or(0, |b| b.len()),
    })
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

    #[test]
    fn v20_structure_aes_gcm_domain_binding_and_local_state_are_verified() {
        use base64::Engine as _;
        use ring::aead::{self, LessSafeKey, UnboundKey};

        let key = [11u8; 32];
        let nonce = [22u8; 12];
        let host = ".accounts.google.com";
        let digest = ring::digest::digest(&ring::digest::SHA256, host.as_bytes());
        let mut payload = digest.as_ref().to_vec();
        payload.extend_from_slice(b"v20-session-token");

        let unbound = UnboundKey::new(&aead::AES_256_GCM, &key).unwrap();
        let sealing = LessSafeKey::new(unbound);
        let mut in_out = payload;
        sealing
            .seal_in_place_append_tag(
                aead::Nonce::assume_unique_for_key(nonce),
                aead::Aad::empty(),
                &mut in_out,
            )
            .unwrap();

        let mut v20_blob = b"v20".to_vec();
        v20_blob.extend_from_slice(&nonce);
        v20_blob.extend_from_slice(&in_out);

        // Authorized decryption with matching key and domain hash succeeds.
        assert_eq!(
            decrypt_v20_with_key(host, &v20_blob, &key),
            Decrypted::Value("v20-session-token".into())
        );
        // Without bypassing App-Bound Elevation Service, read_chromium treats v20
        // as AppBound (never guessing or fabricating values).
        assert_eq!(
            decrypt_value(
                host,
                "",
                &v20_blob,
                Some(&LessSafeKey::new(
                    UnboundKey::new(&aead::AES_256_GCM, &key).unwrap()
                ))
            ),
            Decrypted::AppBound
        );
        // Wrong key or truncated blob fails authentication cleanly.
        assert_eq!(
            decrypt_v20_with_key(host, &v20_blob, &[99u8; 32]),
            Decrypted::Unreadable
        );
        assert_eq!(
            decrypt_v20_with_key(host, b"v20short", &key),
            Decrypted::Unreadable
        );
        // Wrong domain leaves foreign SHA-256 prefix intact (non-UTF-8) -> Unreadable.
        assert_eq!(
            decrypt_v20_with_key(".other.example", &v20_blob, &key),
            Decrypted::Unreadable
        );

        // Local State inspection detects both DPAPI v10 and APPB v20 keys.
        let appb = b"APPB\x01\x00\x00\x00dummy-app-bound-key";
        let dpapi = b"DPAPI\x01\x00\x00\x00dummy-dpapi-key";
        let local_state = serde_json::json!({
            "os_crypt": {
                "encrypted_key": base64::engine::general_purpose::STANDARD.encode(dpapi),
                "app_bound_encrypted_key": base64::engine::general_purpose::STANDARD.encode(appb)
            }
        });
        let info = inspect_local_state(local_state.to_string().as_bytes()).unwrap();
        assert!(info.has_dpapi_v10_key);
        assert!(info.has_app_bound_key);
        assert_eq!(info.app_bound_payload_len, appb.len());
    }

    #[test]
    fn deduplication_iso_expiry_and_granular_counters_work_in_db_and_files() {
        let conn = chromium_db();
        let future_us = chromium_time(NOW + 86_400);
        let past_us = chromium_time(NOW - 86_400);
        // Same (host_key, name, path) twice: newest by last_access_utc comes first and wins.
        conn.execute(
            "INSERT INTO cookies
                (host_key,top_frame_site_key,name,value,encrypted_value,path,expires_utc,is_secure,is_httponly,last_access_utc,samesite,is_persistent)
             VALUES
                ('.yandex.ru','','Session_id','old-val',X'','/',?1,1,1,100,1,1),
                ('.YANDEX.RU','','Session_id','new-val',X'','/',?1,1,1,200,1,1),
                ('.yandex.ru','','expired','x',X'','/',?2,1,1,50,1,1),
                ('.yandex.ru','https://site.example','chip','x',X'','/',?1,1,1,50,1,1),
                ('bad.example','','__Host-bad','x',X'','/sub',?1,0,1,50,1,1),
                ('.app.example','','abe','',X'763230AA','/',?1,1,1,50,1,1)",
            params![future_us, past_us],
        )
        .unwrap();
        let set = read_chromium(&conn, None, NOW).unwrap();
        assert_eq!(set.cookies.len(), 1);
        assert_eq!(set.cookies[0].value, "new-val");
        assert_eq!(set.duplicates, 1);
        assert_eq!(set.expired, 1);
        assert_eq!(set.partitioned, 1);
        assert_eq!(set.malformed, 1);
        assert_eq!(set.skipped, 3);
        assert_eq!(set.app_bound, 1);
        assert_eq!(set.total, 6);

        // JSON with duplicate entry (later replaces earlier), ISO timestamp, expired, and CHIPS.
        let json = r#"[
            {"domain":".google.com","name":"SID","value":"first","expirationDate":"2030-01-01T00:00:00Z"},
            {"domain":".google.com","name":"SID","value":"second","expirationDate":"2030-01-01T00:00:00Z"},
            {"domain":".old.example","name":"old","value":"v","expirationDate":"2020-01-01T00:00:00Z"},
            {"domain":".chip.example","name":"c","value":"v","partitionKey":{"topLevelSite":"https://a.example"}},
            {"domain":"localhost","name":"loc","value":"v"}
        ]"#;
        let parsed = parse_import_file(json.as_bytes(), NOW).unwrap();
        assert_eq!(parsed.cookies.len(), 1);
        assert_eq!(parsed.cookies[0].value, "second");
        assert_eq!(parsed.cookies[0].expires_unix_s, Some(1_893_456_000));
        assert_eq!(parsed.duplicates, 1);
        assert_eq!(parsed.expired, 1);
        assert_eq!(parsed.partitioned, 1);
        assert_eq!(parsed.malformed, 1);
        assert_eq!(parsed.skipped, 3);
        assert_eq!(parsed.total, 5);
    }

    #[test]
    fn parse_iso_unix_s_rejects_overflowing_years_and_impossible_dates() {
        assert_eq!(parse_iso_unix_s("999999999999999999-01-01T00:00:00Z"), None);
        assert_eq!(parse_iso_unix_s("0000-01-01T00:00:00Z"), None);
        assert_eq!(parse_iso_unix_s("-100-01-01T00:00:00Z"), None);
        assert_eq!(parse_iso_unix_s("2026-02-29T00:00:00Z"), None);
        assert_eq!(parse_iso_unix_s("2026-04-31T00:00:00Z"), None);
        assert!(parse_iso_unix_s("2024-02-29T00:00:00Z").is_some());
        assert!(parse_iso_unix_s("2000-02-29T00:00:00Z").is_some());
        assert_eq!(parse_iso_unix_s("1900-02-29T00:00:00Z"), None);
    }

    #[test]
    fn chromium_time_to_unix_s_handles_extreme_values_without_overflow() {
        assert_eq!(chromium_time_to_unix_s(0), None);
        assert_eq!(chromium_time_to_unix_s(i64::MIN), None);
        assert!(chromium_time_to_unix_s(i64::MAX).is_some());
        assert_eq!(chromium_time_to_unix_s(CHROMIUM_EPOCH_OFFSET_US), Some(0));
    }

    #[test]
    fn usable_reason_rejects_control_chars_and_whitespace_in_cookie_fields() {
        let base = Cookie {
            host: ".example.com".into(),
            name: "SID".into(),
            value: "ok".into(),
            path: "/".into(),
            expires_unix_s: Some(NOW + 60),
            secure: true,
            http_only: true,
            same_site: SameSite::Lax,
        };
        assert_eq!(usable_reason(&base, NOW), Ok(()));
        for bad in [
            Cookie {
                host: ".exa\rmple.com".into(),
                ..base.clone()
            },
            Cookie {
                host: ".example.com ".into(),
                ..base.clone()
            },
            Cookie {
                name: "SI\nD".into(),
                ..base.clone()
            },
            Cookie {
                name: "SID ".into(),
                ..base.clone()
            },
            Cookie {
                value: "ok\r\nX-Injected: 1".into(),
                ..base.clone()
            },
            Cookie {
                path: "/\0admin".into(),
                ..base
            },
        ] {
            assert_eq!(usable_reason(&bad, NOW), Err(SkipReason::Malformed));
        }
        assert_eq!(parse_iso_unix_s("+2026-01-01T00:00:00Z"), None);
        assert_eq!(parse_iso_unix_s("2026-01-01T00:00:00++05:00"), None);
        assert_eq!(parse_iso_unix_s("2026-01-01T00:00:00+05:+30"), None);
        assert!(parse_iso_unix_s("2026-01-01T00:00:00+05:30").is_some());
    }

    #[test]
    fn parse_import_file_handles_invalid_utf8_negative_expiry_and_samesite_case() {
        assert_eq!(
            parse_import_file(&[0xFF, 0xFE], NOW),
            Err(CookieFileError::Malformed)
        );
        assert_eq!(
            parse_import_file(b"\xEF\xBB\xBF   \r\n", NOW),
            Err(CookieFileError::Malformed)
        );

        let future = NOW + 3600;
        let netscape = format!(
            "# Netscape HTTP Cookie File\n\
             .neg.example\tTRUE\t/\tTRUE\t-1\tOLD\tv\n\
             .sess.example\tTRUE\t/\tTRUE\t0\tSESS\tv\n\
             .ok.example\tTRUE\t/\tTRUE\t{future}\tOK\tv\n"
        );
        let ns = parse_import_file(netscape.as_bytes(), NOW).unwrap();
        assert_eq!(ns.cookies.len(), 2);
        assert_eq!(ns.expired, 1);
        assert_eq!(ns.total, 3);
        assert_eq!(ns.cookies[0].expires_unix_s, None);
        assert_eq!(ns.cookies[1].expires_unix_s, Some(future));

        let json = format!(
            r#"[
                {{"domain":".a.example","name":"s","value":"v","sameSite":"NO_RESTRICTION","expirationDate":"{future}"}},
                {{"domain":".b.example","name":"l","value":"v","sameSite":"LaX","expirationDate":"{future}"}},
                {{"domain":".c.example","name":"x","value":"v","sameSite":"StRiCt","expirationDate":"NaN"}},
                {{"domain":".d.example","name":"y","value":"v","expirationDate":"Infinity"}}
            ]"#
        );
        let parsed = parse_import_file(json.as_bytes(), NOW).unwrap();
        assert_eq!(parsed.cookies.len(), 2);
        assert_eq!(parsed.cookies[0].same_site, SameSite::None);
        assert_eq!(parsed.cookies[1].same_site, SameSite::Lax);
        assert_eq!(parsed.malformed, 2);
        assert_eq!(parsed.total, 4);
    }

    #[test]
    fn read_cookies_rejects_views_and_handles_legacy_firefox_schema() {
        let view_db = Connection::open_in_memory().unwrap();
        view_db
            .execute_batch("CREATE VIEW moz_cookies AS SELECT 1 AS host;")
            .unwrap();
        assert!(read_firefox(&view_db, NOW).is_err());

        let legacy_ff = Connection::open_in_memory().unwrap();
        legacy_ff
            .execute_batch(
                "CREATE TABLE moz_cookies (
                    host TEXT, name TEXT, value TEXT, path TEXT, expiry INTEGER,
                    isSecure INTEGER, isHttpOnly INTEGER, sameSite INTEGER
                 );
                 INSERT INTO moz_cookies VALUES
                    ('.legacy.example', 'id', 'ok', 'no-slash', 9223372036854775807, 1, 1, 2),
                    ('.neg.example', 'bad', 'v', '/', -9223372036854775808, 0, 0, 0);",
            )
            .unwrap();
        let set = read_firefox(&legacy_ff, NOW).unwrap();
        assert_eq!(set.cookies.len(), 1);
        assert_eq!(set.cookies[0].path, "/");
        assert_eq!(set.cookies[0].same_site, SameSite::Strict);
        assert_eq!(set.expired, 1);
        assert_eq!(set.total, 2);
    }

    #[test]
    fn parse_import_file_truncates_at_max_cookies_with_exact_accounting() {
        use std::fmt::Write as _;
        let future = NOW + 3600;
        let mut buf = String::from("[");
        for i in 0..(MAX_COOKIES + 5) {
            if i > 0 {
                buf.push(',');
            }
            let _ = write!(
                buf,
                r#"{{"domain":".s{i}.example","name":"n","value":"v","expirationDate":{future}}}"#
            );
        }
        buf.push(']');
        let set = parse_import_file(buf.as_bytes(), NOW).unwrap();
        assert_eq!(set.cookies.len(), MAX_COOKIES);
        assert!(set.truncated);
        assert_eq!(
            set.cookies.len() + set.duplicates + set.app_bound + set.unreadable + set.skipped,
            set.total
        );
    }

    #[test]
    fn strip_domain_binding_strips_sha256_prefix_in_place_and_rejects_bad_utf8() {
        let host = ".example.com";
        let digest = ring::digest::digest(&ring::digest::SHA256, host.as_bytes());
        let mut bound = digest.as_ref().to_vec();
        bound.extend_from_slice(b"secret-val");
        assert_eq!(
            strip_domain_binding(host, Zeroizing::new(bound)).as_deref(),
            Some("secret-val")
        );
        assert_eq!(
            strip_domain_binding(host, Zeroizing::new(b"plain".to_vec())).as_deref(),
            Some("plain")
        );
        let mut invalid = digest.as_ref().to_vec();
        invalid.extend_from_slice(&[0xff, 0xfe]);
        assert!(strip_domain_binding(host, Zeroizing::new(invalid)).is_none());
    }
}
