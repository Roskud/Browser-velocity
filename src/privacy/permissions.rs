//! Per-site permission decisions (camera, microphone, location, ...).
//!
//! The browser keeps its own store instead of letting the engine remember
//! decisions inside the profile, so they can be listed and revoked from the
//! privacy page and are dropped together with the profile.

use std::collections::HashMap;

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

/// Permissions shown prominently in the quick-add selector and filter menu.
pub const MANAGEABLE_KINDS: &[&str] = &[
    "microphone",
    "camera",
    "notifications",
    "geolocation",
    "clipboard_read",
    "automatic_downloads",
    "midi",
    "protected_media",
    "window_management",
    "sensors",
    "file_access",
    "local_network",
    "loopback_network",
    "pointer_lock",
    "keyboard_lock",
];

#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
pub struct SitePermission {
    /// Scheme + host (+ port): `https://example.com`.
    pub origin: String,
    pub kind: String,
    pub allow: bool,
    pub updated_at: i64,
}

#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct PermissionSummary {
    pub total: usize,
    pub allowed: usize,
    pub blocked: usize,
}

pub fn is_valid_origin(origin: &str) -> bool {
    !origin.is_empty() && crate::navigation::origin_of(origin).as_deref() == Some(origin)
}

/// Normalizes user-entered site input into a canonical `http(s)` origin.
/// Bare hosts like `discord.com` or `localhost:3000` default to `https://`
/// (or `http://` for bare loopback hosts with no explicit scheme).
pub fn normalize_origin(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 512 {
        return None;
    }
    if is_valid_origin(trimmed) {
        return Some(trimmed.to_string());
    }
    if let Some(origin) = crate::navigation::origin_of(trimmed) {
        return Some(origin);
    }
    if trimmed.contains("://") {
        return None;
    }
    let host_only = trimmed.split('/').next().unwrap_or(trimmed);
    let candidate = if host_only.starts_with("localhost")
        || host_only.starts_with("127.0.0.1")
        || host_only.starts_with("[::1]")
    {
        format!("http://{trimmed}")
    } else {
        format!("https://{trimmed}")
    };
    crate::navigation::origin_of(&candidate)
}

/// Expands a prompt permission kind into the persistent kinds that should be
/// stored when the user clicks Allow or Block. Screen sharing stays one-time.
pub fn remember_kinds_for(kind: &str) -> Vec<&str> {
    match kind {
        "camera_and_ptz" => vec!["camera", "camera_pan_tilt_zoom"],
        "camera_and_microphone" => vec!["camera", "microphone"],
        "screen" | "screen_and_microphone" => Vec::new(),
        other if is_known_kind(other) => vec![other],
        _ => Vec::new(),
    }
}

/// Returns whether a single permission kind can be set explicitly from
/// Settings or the address-bar site-info popup.
pub fn is_settable_kind(kind: &str) -> bool {
    !matches!(
        kind,
        "screen" | "camera_and_microphone" | "screen_and_microphone" | "other"
    ) && is_known_kind(kind)
}

/// Returns all stored decisions for `origin`, sorted by permission kind.
pub fn for_origin(
    decisions: &HashMap<String, HashMap<String, bool>>,
    origin: &str,
) -> Vec<SitePermission> {
    if origin.is_empty() {
        return Vec::new();
    }
    let mut items = Vec::new();
    for (kind, sites) in decisions {
        if let Some(&allow) = sites.get(origin) {
            items.push(SitePermission {
                origin: origin.to_string(),
                kind: kind.clone(),
                allow,
                updated_at: 0,
            });
        }
    }
    items.sort_by(|a, b| a.kind.cmp(&b.kind));
    items
}

/// Derive UI counters and rows from the same SQLite snapshot.
pub fn list_summary(items: &[SitePermission]) -> PermissionSummary {
    let allowed = items.iter().filter(|row| row.allow).count();
    PermissionSummary {
        total: items.len(),
        allowed,
        blocked: items.len() - allowed,
    }
}

/// Counts total, allowed, and blocked permission entries in memory.
pub fn summary_counts(decisions: &HashMap<String, HashMap<String, bool>>) -> PermissionSummary {
    let mut allowed = 0usize;
    let mut blocked = 0usize;
    for sites in decisions.values() {
        for &allow in sites.values() {
            if allow {
                allowed += 1;
            } else {
                blocked += 1;
            }
        }
    }
    PermissionSummary {
        total: allowed + blocked,
        allowed,
        blocked,
    }
}

/// Filters and deterministically sorts stored site permissions on the Rust side.
pub fn filter_and_sort(
    mut items: Vec<SitePermission>,
    query: &str,
    kind_filter: Option<&str>,
    allow_filter: Option<bool>,
) -> Vec<SitePermission> {
    let needle = query.trim().to_ascii_lowercase();
    let kind_filter = kind_filter.map(str::trim).filter(|k| !k.is_empty());
    items.retain(|item| {
        if let Some(kind) = kind_filter {
            if item.kind != kind {
                return false;
            }
        }
        if let Some(allow) = allow_filter {
            if item.allow != allow {
                return false;
            }
        }
        if !needle.is_empty() {
            let origin_match = item.origin.to_ascii_lowercase().contains(&needle);
            let kind_match = item.kind.to_ascii_lowercase().contains(&needle);
            if !origin_match && !kind_match {
                return false;
            }
        }
        true
    });
    items.sort_by(|a, b| a.origin.cmp(&b.origin).then_with(|| a.kind.cmp(&b.kind)));
    items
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

/// A single serialized write on the profile DB worker. Combined prompts
/// commit together even when SQLite rejects the second row.
#[derive(Debug)]
pub enum Change {
    Decide(Vec<(String, String)>, bool),
    Forget(String, Option<String>),
    Clear,
}

impl Change {
    pub fn affects(&self, origin: &str, kind: &str) -> bool {
        match self {
            Self::Decide(keys, _) => keys.iter().any(|(o, k)| o == origin && k == kind),
            Self::Forget(o, k) => o == origin && k.as_deref().is_none_or(|v| v == kind),
            Self::Clear => true,
        }
    }

    pub fn write(&self, conn: &mut Connection) -> Result<usize> {
        match self {
            Self::Decide(keys, allow) => {
                if keys.is_empty() {
                    return Err(crate::storage::Error::Invalid(
                        "empty permission change".into(),
                    ));
                }
                let tx = conn.transaction()?;
                for (origin, kind) in keys {
                    if !set(&tx, origin, kind, *allow)? {
                        return Err(crate::storage::Error::Invalid(
                            "invalid permission entry".into(),
                        ));
                    }
                }
                tx.commit()?;
                Ok(keys.len())
            }
            Self::Forget(origin, Some(kind)) => {
                remove(conn, origin, kind)?;
                Ok(0)
            }
            Self::Forget(origin, None) => remove_origin(conn, origin),
            Self::Clear => clear(conn),
        }
    }
}

/// Stores a decision. Returns false for unknown kinds or malformed origins.
pub fn set(conn: &Connection, origin: &str, kind: &str, allow: bool) -> Result<bool> {
    if !is_known_kind(kind) || !is_valid_origin(origin) {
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
    fn paired_capture_rolls_back_if_second_write_fails() {
        let mut conn = open_memory_connection(&PROFILE_SCHEMA).unwrap();
        conn.execute_batch(
            "CREATE TEMP TRIGGER fail_mic BEFORE INSERT ON site_permissions
            WHEN NEW.kind = 'microphone' BEGIN SELECT RAISE(ABORT, 'no space'); END;",
        )
        .unwrap();
        let change = Change::Decide(
            vec![
                ("https://meet.example".into(), "camera".into()),
                ("https://meet.example".into(), "microphone".into()),
            ],
            true,
        );
        assert!(change.write(&mut conn).is_err());
        assert!(list(&conn).unwrap().is_empty());
        assert!(conn.is_autocommit());
    }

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

    #[test]
    fn remember_kinds_and_normalize_origin_work_for_media_flows() {
        assert_eq!(
            remember_kinds_for("camera_and_microphone"),
            vec!["camera", "microphone"]
        );
        assert!(remember_kinds_for("screen").is_empty());
        assert!(remember_kinds_for("screen_and_microphone").is_empty());
        assert!(remember_kinds_for("not_real").is_empty());
        assert_eq!(remember_kinds_for("microphone"), vec!["microphone"]);
        assert_eq!(remember_kinds_for("notifications"), vec!["notifications"]);

        assert!(is_settable_kind("microphone"));
        assert!(is_settable_kind("camera"));
        assert!(is_settable_kind("notifications"));
        assert!(!is_settable_kind("screen"));
        assert!(!is_settable_kind("camera_and_microphone"));
        assert!(!is_settable_kind("other"));

        assert_eq!(
            normalize_origin("discord.com").as_deref(),
            Some("https://discord.com")
        );
        assert_eq!(
            normalize_origin(" https://discord.com/channels/@me ").as_deref(),
            Some("https://discord.com")
        );
        assert_eq!(
            normalize_origin("localhost:3000").as_deref(),
            Some("http://localhost:3000")
        );
        assert_eq!(normalize_origin("javascript:alert(1)"), None);
        assert_eq!(normalize_origin(""), None);
    }

    #[test]
    fn filter_sort_for_origin_and_summary_counts_are_exact() {
        let mut decisions: HashMap<String, HashMap<String, bool>> = HashMap::new();
        decisions
            .entry("microphone".into())
            .or_default()
            .insert("https://discord.com".into(), true);
        decisions
            .entry("camera".into())
            .or_default()
            .insert("https://discord.com".into(), false);
        decisions
            .entry("notifications".into())
            .or_default()
            .insert("https://telegram.org".into(), true);

        let summary = summary_counts(&decisions);
        assert_eq!(summary.total, 3);
        assert_eq!(summary.allowed, 2);
        assert_eq!(summary.blocked, 1);

        let discord = for_origin(&decisions, "https://discord.com");
        assert_eq!(discord.len(), 2);
        assert_eq!(discord[0].kind, "camera");
        assert!(!discord[0].allow);
        assert_eq!(discord[1].kind, "microphone");
        assert!(discord[1].allow);

        let mut items = discord;
        items.push(SitePermission {
            origin: "https://telegram.org".into(),
            kind: "notifications".into(),
            allow: true,
            updated_at: 1,
        });
        assert_eq!(filter_and_sort(items.clone(), "disc", None, None).len(), 2);
        assert_eq!(
            filter_and_sort(items.clone(), "", Some("notifications"), None).len(),
            1
        );
        assert_eq!(
            filter_and_sort(items.clone(), "", None, Some(false)).len(),
            1
        );
        assert_eq!(
            filter_and_sort(items, "DISCORD", Some("microphone"), Some(true)).len(),
            1
        );
    }
}
