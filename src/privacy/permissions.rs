//! Per-site permission decisions (camera, microphone, location, ...).
//!
//! The browser keeps its own store instead of letting the engine remember
//! decisions inside the profile, so they can be listed and revoked from the
//! privacy page and are dropped together with the profile.

use rusqlite::{params, Connection};
use serde::Serialize;

use crate::storage::{now_ms, Result};

/// Permission kinds a site can ask for, as named in the UI and the database.
pub const KINDS: &[&str] = &[
    "camera",
    "microphone",
    "geolocation",
    "notifications",
    "clipboard_read",
    "sensors",
    "automatic_downloads",
    "file_access",
    "autoplay",
    "local_fonts",
    "midi",
    "window_management",
    "protected_media",
    "storage_access",
    "top_level_storage_access",
    "pointer_lock",
    "keyboard_lock",
    "local_network",
    "loopback_network",
    "ar",
    "vr",
    "camera_pan_tilt_zoom",
    "captured_surface_control",
    "disk_quota",
    "hand_tracking",
    "identity_provider",
    "idle_detection",
    "registers_protocol",
    "web_app_installation",
    "ambient_login",
    "other",
];

#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
pub struct SitePermission {
    /// Scheme + host (+ port): `https://example.com`.
    pub origin: String,
    pub kind: String,
    pub allow: bool,
    pub updated_at: i64,
}

pub fn is_known_kind(kind: &str) -> bool {
    if KINDS.contains(&kind) {
        return true;
    }
    if let Some(scheme) = kind.strip_prefix("external:") {
        let valid_scheme = !scheme.is_empty()
            && scheme.len() <= 32
            && scheme.as_bytes()[0].is_ascii_lowercase()
            && scheme.bytes().all(|b| {
                b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'+' | b'-' | b'.')
            });
        return valid_scheme
            && crate::security::url_policy::decide_external(&format!("{scheme}://x"), true)
                == crate::security::url_policy::ExternalDecision::Prompt;
    }
    false
}

/// Stores a decision. Returns false for unknown kinds or malformed origins.
pub fn set(conn: &Connection, origin: &str, kind: &str, allow: bool) -> Result<bool> {
    if !is_known_kind(kind) || crate::navigation::origin_of(origin).as_deref() != Some(origin) {
        return Ok(false);
    }
    conn.prepare_cached(
        "INSERT INTO site_permissions (origin, kind, decision, updated_at) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(origin, kind) DO UPDATE SET decision = excluded.decision, updated_at = excluded.updated_at",
    )?
    .execute(params![origin, kind, if allow { "allow" } else { "block" }, now_ms()])?;
    Ok(true)
}

pub fn remove(conn: &Connection, origin: &str, kind: &str) -> Result<()> {
    conn.execute(
        "DELETE FROM site_permissions WHERE origin = ?1 AND kind = ?2",
        params![origin, kind],
    )?;
    Ok(())
}

pub fn remove_origin(conn: &Connection, origin: &str) -> Result<usize> {
    Ok(conn.execute("DELETE FROM site_permissions WHERE origin = ?1", [origin])?)
}

pub fn clear(conn: &Connection) -> Result<usize> {
    Ok(conn.execute("DELETE FROM site_permissions", [])?)
}

pub fn list(conn: &Connection) -> Result<Vec<SitePermission>> {
    let mut stmt = conn.prepare_cached(
        "SELECT origin, kind, decision, updated_at FROM site_permissions ORDER BY origin, kind",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok(SitePermission {
            origin: row.get(0)?,
            kind: row.get(1)?,
            allow: row.get::<_, String>(2)? == "allow",
            updated_at: row.get(3)?,
        })
    })?;
    rows.collect::<rusqlite::Result<Vec<_>>>()
        .map_err(Into::into)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::{open_memory_connection, PROFILE_SCHEMA};

    #[test]
    fn store_list_revoke() {
        let conn = open_memory_connection(&PROFILE_SCHEMA).unwrap();
        assert!(set(&conn, "https://example.com", "camera", true).unwrap());
        assert!(set(&conn, "https://example.com", "notifications", false).unwrap());
        assert!(set(&conn, "https://other.example:8443", "geolocation", true).unwrap());
        // Changing a decision replaces it.
        assert!(set(&conn, "https://example.com", "camera", false).unwrap());
        let all = list(&conn).unwrap();
        assert_eq!(all.len(), 3);
        assert!(all
            .iter()
            .all(|p| p.origin != "https://example.com" || !p.allow));
        remove(&conn, "https://example.com", "camera").unwrap();
        assert_eq!(list(&conn).unwrap().len(), 2);
        assert_eq!(remove_origin(&conn, "https://example.com").unwrap(), 1);
        assert_eq!(clear(&conn).unwrap(), 1);
        assert!(list(&conn).unwrap().is_empty());
    }

    #[test]
    fn external_scheme_permissions_are_accepted() {
        let conn = open_memory_connection(&PROFILE_SCHEMA).unwrap();
        assert!(set(&conn, "https://example.com", "external:antigravity", true).unwrap());
        assert!(set(&conn, "https://example.com", "external:opengate", false).unwrap());
        assert_eq!(list(&conn).unwrap().len(), 2);
        assert!(!set(&conn, "https://example.com", "external:", true).unwrap());
        assert!(!set(&conn, "https://example.com", "external:ms-msdt", true).unwrap());
    }

    #[test]
    fn modern_compatibility_permissions_can_be_stored() {
        let conn = open_memory_connection(&PROFILE_SCHEMA).unwrap();
        for kind in [
            "protected_media",
            "storage_access",
            "top_level_storage_access",
            "pointer_lock",
            "keyboard_lock",
            "local_network",
            "loopback_network",
            "ar",
            "vr",
            "camera_pan_tilt_zoom",
            "captured_surface_control",
            "disk_quota",
            "hand_tracking",
            "identity_provider",
            "idle_detection",
            "registers_protocol",
            "web_app_installation",
            "ambient_login",
        ] {
            assert!(
                set(&conn, "https://cinema.example", kind, true).unwrap(),
                "{kind}"
            );
        }
        assert_eq!(list(&conn).unwrap().len(), 18);
    }

    #[test]
    fn rejects_unknown_kinds_and_bad_origins() {
        let conn = open_memory_connection(&PROFILE_SCHEMA).unwrap();
        assert!(!set(&conn, "https://example.com", "root_access", true).unwrap());
        assert!(!set(&conn, "https://example.com", "external:ms-msdt", true).unwrap());
        for origin in [
            "example.com",
            "https://example.com/path",
            "javascript:alert(1)",
            "file:///C:/x",
            "",
            "https://velocity-internal.localhost@evil.example",
        ] {
            assert!(!set(&conn, origin, "camera", true).unwrap(), "{origin}");
        }
        assert!(list(&conn).unwrap().is_empty());
    }
}
