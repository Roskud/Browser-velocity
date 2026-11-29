//! Reading cookies (login sessions) from another browser on this computer.
//!
//! Cookies do not go into Velocity's database like bookmarks and history;
//! they are handed to the web engine's own cookie store (on Windows, through
//! WebView2's cookie manager - see [`crate::webview::win`]). This module only
//! reads and decrypts them.
//!
//! * **Firefox** keeps cookies in `cookies.sqlite` (`moz_cookies`), in the
//!   clear: they read directly.
//! * **Chromium** keeps them in `Cookies` (`Network/Cookies` in newer
//!   versions). Each value is encrypted. The older scheme (`v10`/`v11`) is
//!   AES-256-GCM with a key kept in `Local State`, wrapped by Windows DPAPI
//!   for the current user - so the same user can read it. The newer
//!   "app-bound" scheme (`v20`, Chrome/Edge 127+) needs the browser's own
//!   elevated service and cannot be read from outside; those cookies are
//!   counted as unreadable, not guessed at.
//!
//! Nothing here reads a password file.

use rusqlite::Connection;

use super::Unusable;

/// The most cookies taken from one profile.
pub const MAX_COOKIES: usize = 20_000;
/// The largest `Local State` read for the key.
pub const MAX_LOCAL_STATE_BYTES: u64 = 8 * 1024 * 1024;

/// How a cookie restricts cross-site sending.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SameSite {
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
    /// Rows that were not usable (no host or name, a bad row).
    pub skipped: usize,
    /// Cookies whose value could not be decrypted - app-bound encryption, or
    /// a value that did not come out as text.
    pub unreadable: usize,
    /// The profile had more than [`MAX_COOKIES`]; the rest was left.
    pub truncated: bool,
}

impl CookieSet {
    fn push(&mut self, cookie: Cookie) -> bool {
        if self.cookies.len() >= MAX_COOKIES {
            self.truncated = true;
            return false;
        }
        self.cookies.push(cookie);
        true
    }
}

fn same_site_from(value: i64) -> SameSite {
    match value {
        0 => SameSite::None,
        1 => SameSite::Lax,
        2 => SameSite::Strict,
        _ => SameSite::Unspecified,
    }
}

// ---------------------------------------------------------------- Firefox --

/// Reads cookies from a Firefox `cookies.sqlite`. The values are not
/// encrypted.
pub(crate) fn read_firefox(conn: &Connection) -> Result<CookieSet, Unusable> {
    super::require_table(conn, "moz_cookies")?;
    let mut set = CookieSet::default();
    // `expiry` is in whole seconds; `sameSite` is 0 none, 1 lax, 2 strict.
    let mut statement = conn.prepare(
        "SELECT host, name, value, path, expiry, isSecure, isHttpOnly, sameSite
         FROM moz_cookies LIMIT ?1",
    )?;
    let mut rows = statement.query([MAX_COOKIES as i64 + 1])?;
    while let Some(row) = rows.next()? {
        let (Ok(host), Ok(name)) = (row.get::<_, String>(0), row.get::<_, String>(1)) else {
            set.skipped += 1;
            continue;
        };
        if host.is_empty() || name.is_empty() {
            set.skipped += 1;
            continue;
        }
        // Seconds, or milliseconds in newer versions: no cookie expires
        // in the year 5000, so a number that large is milliseconds.
        let expiry = match row.get::<_, i64>(4).unwrap_or(0) {
            ms if ms > 100_000_000_000 => ms / 1000,
            seconds => seconds,
        };
        let cookie = Cookie {
            host,
            name,
            value: row.get::<_, String>(2).unwrap_or_default(),
            path: row.get::<_, String>(3).unwrap_or_else(|_| "/".into()),
            expires_unix_s: (expiry > 0).then_some(expiry),
            secure: row.get::<_, i64>(5).unwrap_or(0) != 0,
            http_only: row.get::<_, i64>(6).unwrap_or(0) != 0,
            same_site: same_site_from(row.get::<_, i64>(7).unwrap_or(-1)),
        };
        if !set.push(cookie) {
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
enum Decrypted {
    Value(String),
    /// App-bound (v20) or a value this cannot decrypt.
    Unreadable,
}

/// Decrypts a Chromium cookie value. `plain` is the unencrypted `value`
/// column (used when nothing is encrypted); `encrypted` is the
/// `encrypted_value` column; `key` is the AES key from `Local State`, if it
/// could be read.
fn decrypt_value(host: &str, plain: &str, encrypted: &[u8], key: Option<&[u8; 32]>) -> Decrypted {
    if encrypted.is_empty() {
        return Decrypted::Value(plain.to_string());
    }
    // Since version 130 the encrypted text starts with the SHA-256 of the
    // cookie's domain, which binds the value to it; the value follows.
    let bound_to_host = |bytes: Vec<u8>| -> Option<String> {
        let digest = ring::digest::digest(&ring::digest::SHA256, host.as_bytes());
        let value = match bytes.strip_prefix(digest.as_ref()) {
            Some(rest) => rest.to_vec(),
            None => bytes,
        };
        String::from_utf8(value).ok()
    };
    let prefix = &encrypted[..encrypted.len().min(3)];
    match prefix {
        b"v10" | b"v11" => {
            let Some(key) = key else {
                return Decrypted::Unreadable;
            };
            // v10/v11: "v10" + 12-byte nonce + ciphertext + 16-byte tag.
            if encrypted.len() < 3 + 12 + 16 {
                return Decrypted::Unreadable;
            }
            let nonce = &encrypted[3..15];
            let body = &encrypted[15..];
            match aes_gcm_open(key, nonce, body).and_then(bound_to_host) {
                Some(value) => Decrypted::Value(value),
                None => Decrypted::Unreadable,
            }
        }
        // App-bound encryption (Chrome/Edge 127+): the key is held by the
        // browser's own elevated service and cannot be had from outside.
        b"v20" => Decrypted::Unreadable,
        // No known prefix: a DPAPI blob of its own, as versions before 80
        // kept every value.
        _ => match dpapi_unwrap(encrypted).and_then(bound_to_host) {
            Some(value) => Decrypted::Value(value),
            None => Decrypted::Unreadable,
        },
    }
}

/// AES-256-GCM decryption: `body` is the ciphertext followed by the 16-byte
/// tag, `nonce` is 12 bytes.
fn aes_gcm_open(key: &[u8; 32], nonce: &[u8], body: &[u8]) -> Option<Vec<u8>> {
    use ring::aead;
    let nonce: [u8; 12] = nonce.try_into().ok()?;
    let unbound = aead::UnboundKey::new(&aead::AES_256_GCM, key).ok()?;
    let opening = aead::LessSafeKey::new(unbound);
    let mut buffer = body.to_vec();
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
pub(crate) fn read_chromium(
    conn: &Connection,
    key: Option<&[u8; 32]>,
) -> Result<CookieSet, Unusable> {
    super::require_table(conn, "cookies")?;
    let mut set = CookieSet::default();
    // `expires_utc` is microseconds since 1601; `samesite` is -1 unspecified,
    // 0 none, 1 lax, 2 strict; `is_persistent` 0 means a session cookie.
    let mut statement = conn.prepare(
        "SELECT host_key, name, value, encrypted_value, path, expires_utc,
                is_secure, is_httponly, samesite, is_persistent
         FROM cookies LIMIT ?1",
    )?;
    let mut rows = statement.query([MAX_COOKIES as i64 + 1])?;
    while let Some(row) = rows.next()? {
        let (Ok(host), Ok(name)) = (row.get::<_, String>(0), row.get::<_, String>(1)) else {
            set.skipped += 1;
            continue;
        };
        if host.is_empty() || name.is_empty() {
            set.skipped += 1;
            continue;
        }
        let plain = row.get::<_, String>(2).unwrap_or_default();
        let encrypted = row.get::<_, Vec<u8>>(3).unwrap_or_default();
        let value = match decrypt_value(&host, &plain, &encrypted, key) {
            Decrypted::Value(value) => value,
            Decrypted::Unreadable => {
                set.unreadable += 1;
                continue;
            }
        };
        let persistent = row.get::<_, i64>(9).unwrap_or(1) != 0;
        let expires = chromium_time_to_unix_s(row.get::<_, i64>(5).unwrap_or(0));
        let cookie = Cookie {
            host,
            name,
            value,
            path: row.get::<_, String>(4).unwrap_or_else(|_| "/".into()),
            expires_unix_s: if persistent { expires } else { None },
            secure: row.get::<_, i64>(6).unwrap_or(0) != 0,
            http_only: row.get::<_, i64>(7).unwrap_or(0) != 0,
            same_site: same_site_from(row.get::<_, i64>(8).unwrap_or(-1)),
        };
        if !set.push(cookie) {
            break;
        }
    }
    Ok(set)
}

/// The AES key a Chromium `Local State` holds for cookie encryption, read
/// as the current Windows user (the key is wrapped by DPAPI). `None` when
/// the file has no such key, or it cannot be unwrapped (another user, a
/// newer scheme), or this is not Windows.
pub fn os_crypt_key(local_state: &[u8]) -> Option<[u8; 32]> {
    let value: serde_json::Value = serde_json::from_slice(local_state).ok()?;
    let encoded = value.get("os_crypt")?.get("encrypted_key")?.as_str()?;
    use base64::Engine as _;
    let wrapped = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .ok()?;
    // The key is prefixed with "DPAPI"; the rest is a DPAPI blob.
    let blob = wrapped.strip_prefix(b"DPAPI")?;
    let key = dpapi_unwrap(blob)?;
    key.try_into().ok()
}

fn dpapi_unwrap(blob: &[u8]) -> Option<Vec<u8>> {
    crate::security::vault::unprotect_foreign(blob)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::params;

    fn firefox_db() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE moz_cookies (
                id INTEGER PRIMARY KEY, host TEXT, name TEXT, value TEXT, path TEXT,
                expiry INTEGER, isSecure INTEGER, isHttpOnly INTEGER, sameSite INTEGER);",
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
                    ('shop.example','cart','a=1','/',0,0,0,1),
                    ('','bad','x','/',0,0,0,0)",
            [],
        )
        .unwrap();
        let set = read_firefox(&conn).unwrap();
        assert_eq!(set.skipped, 1); // the row with no host
        assert_eq!(set.cookies.len(), 2);
        let sid = &set.cookies[0];
        assert_eq!(
            (sid.host.as_str(), sid.name.as_str(), sid.value.as_str()),
            (".example.com", "SID", "secret")
        );
        assert_eq!(sid.expires_unix_s, Some(2_000_000_000));
        assert!(sid.secure && sid.http_only);
        assert_eq!(sid.same_site, SameSite::Strict);
        // A session cookie (expiry 0) has no expiry.
        assert_eq!(set.cookies[1].expires_unix_s, None);
        assert_eq!(set.cookies[1].same_site, SameSite::Lax);
    }

    fn seal_v10(key: &[u8; 32], nonce: &[u8; 12], value: &str) -> Vec<u8> {
        seal_v10_bytes(key, nonce, value.as_bytes())
    }

    fn seal_v10_bytes(key: &[u8; 32], nonce: &[u8; 12], value: &[u8]) -> Vec<u8> {
        use ring::aead;
        let unbound = aead::UnboundKey::new(&aead::AES_256_GCM, key).unwrap();
        let sealing = aead::LessSafeKey::new(unbound);
        let mut buffer = value.to_vec();
        let tag = sealing
            .seal_in_place_separate_tag(
                aead::Nonce::assume_unique_for_key(*nonce),
                aead::Aad::empty(),
                &mut buffer,
            )
            .unwrap();
        let mut out = b"v10".to_vec();
        out.extend_from_slice(nonce);
        out.extend_from_slice(&buffer);
        out.extend_from_slice(tag.as_ref());
        out
    }

    fn chromium_db() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE cookies (
                host_key TEXT, name TEXT, value TEXT, encrypted_value BLOB, path TEXT,
                expires_utc INTEGER, is_secure INTEGER, is_httponly INTEGER, samesite INTEGER,
                is_persistent INTEGER);",
        )
        .unwrap();
        conn
    }

    #[test]
    fn chromium_cookies_decrypt_with_the_key_and_app_bound_is_left() {
        let key = [7u8; 32];
        let nonce = [3u8; 12];
        let conn = chromium_db();
        // An encrypted (v10) cookie, an app-bound (v20) cookie, a plaintext
        // one, and a row with no name.
        let sealed = seal_v10(&key, &nonce, "the-session-value");
        let app_bound = b"v20\x00\x01\x02 cannot be read".to_vec();
        conn.execute(
            "INSERT INTO cookies
                (host_key,name,value,encrypted_value,path,expires_utc,is_secure,is_httponly,samesite,is_persistent)
             VALUES
                ('.example.com','SID','',?1,'/',13350000000000000,1,1,2,1),
                ('.example.com','APP','',?2,'/',0,0,0,-1,0),
                ('plain.example','p','openvalue',X'','/',0,0,0,0,1),
                ('nohost','','',X'','/',0,0,0,0,1)",
            params![sealed, app_bound],
        )
        .unwrap();

        // With the key: the v10 cookie decrypts, v20 is unreadable, the
        // plaintext one is taken, the nameless one is skipped.
        let set = read_chromium(&conn, Some(&key)).unwrap();
        assert_eq!(set.unreadable, 1, "the app-bound cookie");
        assert_eq!(set.skipped, 1, "the nameless row");
        assert_eq!(set.cookies.len(), 2);
        let sid = set.cookies.iter().find(|c| c.name == "SID").unwrap();
        assert_eq!(sid.value, "the-session-value");
        assert!(sid.expires_unix_s.is_some());
        let plain = set.cookies.iter().find(|c| c.name == "p").unwrap();
        assert_eq!(plain.value, "openvalue");

        // Without the key: the encrypted one is unreadable too; plaintext
        // still comes through.
        let set = read_chromium(&conn, None).unwrap();
        assert_eq!(set.unreadable, 2);
        assert_eq!(set.cookies.len(), 1);
        assert_eq!(set.cookies[0].name, "p");
    }

    #[test]
    fn values_bound_to_their_domain_lose_the_binding() {
        let key = [5u8; 32];
        let conn = chromium_db();
        let digest = ring::digest::digest(&ring::digest::SHA256, b".example.com");
        let mut bound = digest.as_ref().to_vec();
        bound.extend_from_slice(b"token-123");
        let sealed = seal_v10_bytes(&key, &[4u8; 12], &bound);
        conn.execute(
            "INSERT INTO cookies
                (host_key,name,value,encrypted_value,path,expires_utc,is_secure,is_httponly,samesite,is_persistent)
             VALUES ('.example.com','SID','',?1,'/',0,1,1,1,1)",
            params![sealed],
        )
        .unwrap();
        let set = read_chromium(&conn, Some(&key)).unwrap();
        assert_eq!(set.cookies.len(), 1);
        assert_eq!(set.cookies[0].value, "token-123");
    }

    #[test]
    fn a_wrong_key_does_not_pass_a_garbage_value() {
        let conn = chromium_db();
        let sealed = seal_v10(&[1u8; 32], &[9u8; 12], "value");
        conn.execute(
            "INSERT INTO cookies
                (host_key,name,value,encrypted_value,path,expires_utc,is_secure,is_httponly,samesite,is_persistent)
             VALUES ('.example.com','SID','',?1,'/',0,0,0,0,1)",
            params![sealed],
        )
        .unwrap();
        // A different key: the tag check fails, so nothing is handed on.
        let set = read_chromium(&conn, Some(&[2u8; 32])).unwrap();
        assert_eq!(set.cookies.len(), 0);
        assert_eq!(set.unreadable, 1);
    }

    #[test]
    fn the_os_crypt_key_needs_the_dpapi_prefix() {
        // Not Windows here, so even a well-formed key does not unwrap; but
        // the parsing up to DPAPI is exercised, and a missing key is None.
        assert!(os_crypt_key(b"not json").is_none());
        assert!(os_crypt_key(br#"{"os_crypt":{}}"#).is_none());
    }
}
