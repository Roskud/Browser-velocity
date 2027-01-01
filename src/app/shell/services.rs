//! Services of the running profile that windows and command handlers use:
//! proxy status, downloads summary, site permissions, application info.

use std::{
    collections::{HashMap, HashSet},
    time::Instant,
};

use serde_json::{json, Value};
use tao::window::WindowId;

use super::{state::Responder, Core};
use crate::{
    browser::window::BrowserWindow,
    privacy::permissions::{self, Change},
    tabs::Tab,
};

pub enum PermissionReply {
    Prompt(WindowId),
    Command(Responder),
}

pub use crate::proxy::service::RouteSummary;

/// Profile metadata loaded in the single startup database batch so the UI
/// thread does not wait on three extra worker round-trips before opening the
/// first window.
pub(super) struct StartupServices {
    permissions: HashMap<String, HashMap<String, bool>>,
    filter: Option<(String, Vec<String>, Option<String>)>,
    site_prefs: Option<(HashMap<String, f64>, HashMap<String, u16>, HashSet<String>)>,
}

fn read_permissions(conn: &rusqlite::Connection) -> HashMap<String, HashMap<String, bool>> {
    let items = match permissions::list(conn) {
        Ok(items) => items,
        Err(err) => {
            tracing::error!(%err, "cannot load site permissions");
            return HashMap::new();
        }
    };
    let mut decisions = HashMap::new();
    for p in items {
        decisions
            .entry(p.kind)
            .or_insert_with(HashMap::new)
            .insert(p.origin, p.allow);
    }
    decisions
}

fn read_filter(
    conn: &rusqlite::Connection,
) -> crate::storage::Result<(String, Vec<String>, Option<String>)> {
    use crate::privacy::{CUSTOM_RULES_KEY, SITE_PROTECTION_KEY};
    let rules: Option<String> = rusqlite::OptionalExtension::optional(conn.query_row(
        "SELECT value FROM settings WHERE key = ?1",
        [CUSTOM_RULES_KEY],
        |row| row.get(0),
    ))?;
    let mut stmt =
        conn.prepare("SELECT host FROM site_settings WHERE key = ?1 AND value = 'off'")?;
    let sites = stmt
        .query_map([SITE_PROTECTION_KEY], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let lists: Option<String> = rusqlite::OptionalExtension::optional(conn.query_row(
        "SELECT value FROM settings WHERE key = ?1",
        [crate::privacy::lists::LISTS_KEY],
        |row| row.get(0),
    ))?;
    Ok((rules.unwrap_or_default(), sites, lists))
}

fn read_site_preferences(
    conn: &rusqlite::Connection,
) -> crate::storage::Result<(HashMap<String, f64>, HashMap<String, u16>, HashSet<String>)> {
    use crate::browser::{volume::SITE_VOLUME_KEY, SITE_MUTE_KEY, SITE_ZOOM_KEY};
    let mut stmt =
        conn.prepare("SELECT host, key, value FROM site_settings WHERE key IN (?1, ?2, ?3)")?;
    let mut rows = stmt.query([SITE_VOLUME_KEY, SITE_ZOOM_KEY, SITE_MUTE_KEY])?;
    let mut zoom = HashMap::new();
    let mut volume = HashMap::new();
    let mut muted = HashSet::new();
    while let Some(row) = rows.next()? {
        let (Ok(host), Ok(key), Ok(value)) = (
            row.get_ref(0)?.as_str(),
            row.get_ref(1)?.as_str(),
            row.get_ref(2)?.as_str(),
        ) else {
            continue;
        };
        if key == SITE_VOLUME_KEY {
            if let Some(percent) = value
                .parse::<u16>()
                .ok()
                .filter(|v| crate::browser::volume::valid_site_volume(*v))
            {
                volume.insert(host.to_owned(), percent);
            }
        } else if key == SITE_MUTE_KEY {
            if value == "1" && !host.is_empty() {
                muted.insert(host.to_owned());
            }
        } else if let Some(level) = value
            .parse::<f64>()
            .ok()
            .filter(|v| crate::browser::valid_site_zoom(*v))
        {
            zoom.insert(host.to_owned(), level);
        }
    }
    Ok((zoom, volume, muted))
}

pub(super) fn load_startup_services(conn: &rusqlite::Connection) -> StartupServices {
    let permissions = read_permissions(conn);
    let filter = match read_filter(conn) {
        Ok(data) => Some(data),
        Err(err) => {
            tracing::error!(%err, "cannot load the content filter settings");
            None
        }
    };
    let site_prefs = match read_site_preferences(conn) {
        Ok(data) => Some(data),
        Err(err) => {
            tracing::error!(%err, "cannot load site zoom and volume");
            None
        }
    };
    StartupServices {
        permissions,
        filter,
        site_prefs,
    }
}

impl Core {
    /// Starts background services (called once, before the first window).
    pub fn start_services(&mut self) {
        self.start_services_with(None);
    }

    pub(super) fn start_services_with(&mut self, preloaded: Option<StartupServices>) {
        let events = self.events.clone();
        let notifier: crate::proxy::service::Notifier = std::sync::Arc::new(move |event| {
            let _ = events.send_event(super::UserEvent::Task(Box::new(move |app| {
                app.on_proxy_event(event)
            })));
        });
        // The profile directory only seeds the gateway's port numbers, so
        // they stay the same from run to run.
        let seed = self.profile_paths.dir().to_string_lossy().into_owned();
        self.proxy.start(
            &self.db,
            &self.settings,
            self.vault.clone(),
            notifier,
            &seed,
        );
        self.default_network = self.proxy.default_network(&self.settings);
        let data = preloaded.unwrap_or_else(|| {
            match self.db.call(|conn| Ok(load_startup_services(conn))) {
                Ok(data) => data,
                Err(err) => {
                    tracing::error!(%err, "cannot load startup services");
                    StartupServices {
                        permissions: HashMap::new(),
                        filter: None,
                        site_prefs: None,
                    }
                }
            }
        });
        self.permissions = data.permissions;
        #[cfg(all(windows, feature = "cef-engine"))]
        for kind in ["microphone", "camera"] {
            if let Some(sites) = self.permissions.get(kind) {
                for (origin, &allow) in sites {
                    crate::webview::host::sync_media_permission(origin, kind, Some(allow));
                }
            }
        }
        self.apply_filter(data.filter);
        if let Some((zoom, volume, muted)) = data.site_prefs {
            self.site_zoom = zoom;
            self.site_volume = volume;
            self.site_muted = muted;
        }
    }

    fn apply_filter(&mut self, loaded: Option<(String, Vec<String>, Option<String>)>) {
        if let Some((rules, sites, lists)) = loaded {
            // The built-in rules and the user's at once; the lists, which
            // take a moment to read, follow (`rebuild_filter`).
            self.filter.set_custom_rules(&rules);
            self.filter.set_sites_off(sites);
            self.custom_rules = rules;
            self.filter_lists = lists
                .map(|json| crate::privacy::lists::ListsState::from_json(&json))
                .unwrap_or_default();
            crate::privacy::commands::rebuild_filter(self);
            crate::privacy::commands::refresh_lists_later(self);
        }
        self.filter.set_enabled(self.settings.adblock_enabled);
    }

    /// Loads caches and runs deferred extension store maintenance that are not
    /// needed for the first paint.
    pub fn load_startup_caches(&mut self) {
        let extensions_root = crate::extensions::store::root_of(self.profile_paths.dir());
        let db = self.db.clone();
        let metrics = self.metrics.clone();
        if let Err(err) = std::thread::Builder::new()
            .name("velocity-extension-cleanup".into())
            .spawn(move || {
                metrics.mark("extension_gc_start");
                match crate::extensions::store::collect_garbage(&db, &extensions_root) {
                    Ok(removed) => tracing::debug!(removed, "extension cleanup finished"),
                    Err(err) => tracing::warn!(%err, "extension cleanup failed"),
                }
                metrics.mark("extension_gc_end");
            })
        {
            tracing::warn!(%err, "extension cleanup could not start");
        }
        self.db_then(
            |conn| crate::history::startup_favicons(conn),
            |app, result| {
                let rows = match result {
                    Ok(rows) => rows,
                    Err(err) => {
                        tracing::warn!(%err, "cannot load startup favicons");
                        return;
                    }
                };
                // Oldest first, so the most recently updated of these
                // ends up least likely to be evicted first.
                for (host, data) in rows.into_iter().rev() {
                    app.core.remember_loaded_favicon(host, data);
                }
                // The bookmarks bar shows them too.
                app.core.bookmarks_rev += 1;
                for win in app.windows.values_mut() {
                    win.fill_cached_tab_icons(&app.core);
                    win.mark_dirty();
                }
            },
        );
    }

    /// Periodic work (every housekeeping interval).
    pub fn tick(&mut self) {}

    /// Next time the application must wake up for a service.
    pub fn next_deadline(&self) -> Option<Instant> {
        [
            self.proxy.next_deadline(),
            self.cookie_job.as_ref().map(|job| job.due()),
        ]
        .into_iter()
        .flatten()
        .min()
    }

    /// Called right before the windows are destroyed at exit.
    pub fn before_exit(&mut self, windows: &HashMap<WindowId, BrowserWindow>) {
        let clear = self.settings.clear_on_exit.clone();
        if clear.cookies || clear.cache {
            super::data::clear_at_exit(self, windows, clear.cookies, clear.cache);
        }
        self.proxy.shutdown();
    }

    /// Re-reads proxy configuration after proxy settings changed.
    pub fn apply_proxy_settings(&mut self) {
        self.proxy.apply_settings(&self.settings);
    }

    pub fn proxy_exists(&self, id: i64) -> bool {
        self.proxy.exists(id)
    }

    /// Switches to the next proxy in the rotation pool. Returns its name.
    pub fn rotate_proxy(&mut self) -> Option<String> {
        self.proxy.rotate_now()
    }

    /// The route chip of the toolbar for the active tab.
    pub fn proxy_summary(&self, active: Option<&Tab>) -> Value {
        self.proxy.chip(&self.settings, active)
    }

    pub fn route_for_host(&self, host: &str, tab: Option<&Tab>) -> RouteSummary {
        self.proxy.route_summary(&self.settings, host, tab)
    }

    /// Do the proxy settings promise something the engine of this run
    /// cannot deliver (a route, or the WebRTC guard of a mandatory proxy)?
    /// Unlike other reasons for a restart this one is not noted down but
    /// asked each time: changing the settings back takes it away.
    pub fn route_restart_needed(&self) -> bool {
        self.proxy.restart_needed(&self.settings)
    }

    /// Is a restart called for, for any reason?
    pub fn restart_wanted(&self) -> bool {
        self.restart_pending || self.proxy.restart_wanted(&self.settings)
    }

    /// Download indicator of the toolbar of a window (`private`: of a
    /// private one): the downloads of its own kind, as its list shows them.
    pub fn downloads_summary(&self, private: bool) -> Value {
        let mut active = 0usize;
        let (mut received, mut total) = (0i64, 0i64);
        for download in self.downloads_live.values() {
            if download.private != private {
                continue;
            }
            active += 1;
            if download.total > 0 {
                received = received.saturating_add(download.received.max(0));
                total = total.saturating_add(download.total);
            }
        }
        json!({
            "active": active,
            "progress": if total > 0 { Some((received as f64 / total as f64).clamp(0.0, 1.0)) } else { None },
        })
    }

    /// Stored decision for a site permission, if any.
    pub fn permission_for(&self, origin: &str, kind: &str) -> Option<bool> {
        // Never reuse an earlier grant during a pending revoke. A second
        // prompt must also not turn a pending Allow into a permanent grant.
        if self
            .pending_permissions
            .iter()
            .any(|change| change.affects(origin, kind))
        {
            return Some(false);
        }
        self.permissions.get(kind)?.get(origin).copied()
    }

    pub fn cache_permission(&mut self, origin: &str, kind: &str, allow: bool) -> bool {
        if !permissions::is_known_kind(kind) || !permissions::is_valid_origin(origin) {
            return false;
        }
        self.permissions
            .entry(kind.to_owned())
            .or_default()
            .insert(origin.to_owned(), allow);
        true
    }

    pub fn change_permissions(&mut self, change: Change, reply: PermissionReply) {
        use std::sync::Arc;
        let change = Arc::new(change);
        self.pending_permissions.push(change.clone());
        let write = change.clone();
        self.db_then(
            move |conn| write.write(conn),
            move |app, result| {
                let core = &mut app.core;
                core.pending_permissions
                    .retain(|p| !Arc::ptr_eq(p, &change));
                let success = result.is_ok();
                // Mirror persisted microphone/camera choices into non-private
                // Chromium HostContentSettingsMaps so `enumerateDevices()`
                // shows real hardware labels after Allow and revocations take
                // effect immediately. Failed Allow writes are never mirrored.
                #[cfg(all(windows, feature = "cef-engine"))]
                {
                    use crate::webview::host::sync_media_permission;
                    match change.as_ref() {
                        Change::Decide(keys, allow) if success || !*allow => {
                            for (origin, kind) in keys {
                                if matches!(kind.as_str(), "microphone" | "camera") {
                                    sync_media_permission(origin, kind, Some(*allow));
                                }
                            }
                        }
                        Change::Decide(_, _) => {}
                        Change::Forget(origin, kind) => match kind.as_deref() {
                            None => {
                                sync_media_permission(origin, "microphone", None);
                                sync_media_permission(origin, "camera", None);
                            }
                            Some(k @ ("microphone" | "camera")) => {
                                sync_media_permission(origin, k, None);
                            }
                            Some(_) => {}
                        },
                        Change::Clear => {
                            for kind in ["microphone", "camera"] {
                                if let Some(sites) = core.permissions.get(kind) {
                                    for origin in sites.keys() {
                                        sync_media_permission(origin, kind, None);
                                    }
                                }
                            }
                        }
                    }
                }
                // On an explicit settings edit, invalidate Chromium's old
                // answer too, including a stored denial. Do not clear the
                // answer to a successful live prompt (needed by workers).
                #[cfg(all(windows, feature = "cef-engine"))]
                if matches!(&reply, PermissionReply::Command(_)) || !success {
                    use crate::webview::host::reset_notification;
                    match change.as_ref() {
                        Change::Decide(keys, _) => {
                            for (origin, kind) in keys {
                                if kind == "notifications" {
                                    reset_notification(origin);
                                }
                            }
                        }
                        Change::Forget(origin, kind) => {
                            if kind.as_deref().is_none_or(|k| k == "notifications") {
                                reset_notification(origin);
                            }
                        }
                        Change::Clear => {
                            if let Some(sites) = core.permissions.get("notifications") {
                                for origin in sites.keys() {
                                    reset_notification(origin);
                                }
                            }
                        }
                    }
                }
                // The DB worker serializes commits and posts completions in order.
                // Failed grants never enter memory. Failed revocations must not
                // restore a cached Allow while the user is fixing storage.
                match change.as_ref() {
                    Change::Decide(keys, allow) if success || !*allow => {
                        for (origin, kind) in keys {
                            core.cache_permission(origin, kind, *allow);
                        }
                    }
                    Change::Decide(_, _) => {}
                    Change::Forget(origin, kind) if success => {
                        core.forget_permission(origin, kind.as_deref())
                    }
                    Change::Clear if success => core.clear_permissions(),
                    Change::Forget(..) | Change::Clear => {
                        for (kind, sites) in &mut core.permissions {
                            for (origin, allow) in sites {
                                if change.affects(origin, kind) {
                                    *allow = false;
                                }
                            }
                        }
                    }
                }
                if let Err(err) = &result {
                    tracing::warn!(%err, "could not save site permission changes");
                }
                if success && matches!(&reply, PermissionReply::Command(_)) {
                    for win in app.windows.values_mut().filter(|w| !w.private) {
                        let withdrawn = win.infobars.withdraw_permissions(&change);
                        if !withdrawn.is_empty() {
                            for (tab, request) in withdrawn {
                                win.resolve_permission(tab, request, None);
                            }
                            win.mark_dirty();
                        }
                    }
                }
                match reply {
                    PermissionReply::Prompt(window) => {
                        if !success {
                            if let Some(win) = app.windows.get(&window) {
                                win.toast("error", "permission.save_failed", json!({}));
                            }
                        }
                    }
                    PermissionReply::Command(responder) => {
                        responder.send(
                            result
                                .map(|count| match change.as_ref() {
                                    Change::Decide(keys, allow) => {
                                        json!({"origin":keys[0].0,"kind":keys[0].1,"allow":allow})
                                    }
                                    Change::Forget(..) => Value::Null,
                                    Change::Clear => json!({"removed":count}),
                                })
                                .map_err(Into::into),
                        );
                    }
                }
            },
        );
    }

    pub fn forget_permission(&mut self, origin: &str, kind: Option<&str>) {
        match kind {
            Some(kind) => {
                if let Some(decisions) = self.permissions.get_mut(kind) {
                    decisions.remove(origin);
                }
            }
            None => {
                for decisions in self.permissions.values_mut() {
                    decisions.remove(origin);
                }
            }
        }
    }

    pub fn clear_permissions(&mut self) {
        self.permissions.clear();
    }

    pub fn site_permissions(&self, origin: &str) -> Vec<permissions::SitePermission> {
        permissions::for_origin(&self.permissions, origin)
    }

    /// The web engine's processes with their roles and resource usage.
    pub fn engine_processes(&self) -> Vec<crate::performance::engine::EngineProcess> {
        let kinds: Vec<(u32, String)> = self
            .contexts
            .values()
            .flat_map(|context| context.process_kinds())
            .collect();
        crate::performance::engine::engine_processes_with(&kinds)
    }

    /// Facts for the About page and diagnostics.
    pub fn app_info(&self) -> Value {
        // The page writes the build number in the words of its language.
        let (os, os_build) = super::platform::os_version();
        json!({
            "name": crate::PRODUCT_NAME,
            "version": crate::VERSION,
            "engine": crate::webview::engine_description(),
            "engine_version": crate::webview::engine_version(),
            "os": os,
            "os_build": os_build,
            "profile": { "id": self.profile.id, "name": self.profile.name },
            "data_dir": self.paths.root().to_string_lossy(),
            "profile_dir": self.profile_paths.dir().to_string_lossy(),
            "vault": self.vault.description(),
            "vault_persistent": self.vault.is_persistent(),
            // What the page says in its own words: a kind, not a description.
            "network": match &self.default_network {
                crate::webview::args::NetworkMode::Direct => "direct",
                crate::webview::args::NetworkMode::System => "system",
                crate::webview::args::NetworkMode::Gateway { .. } => "gateway",
                crate::webview::args::NetworkMode::PacUrl(_) => "pac",
            },
            "restart_pending": self.restart_wanted(),
            "build": if cfg!(debug_assertions) { "debug" } else { "release" },
            "target": std::env::consts::ARCH,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::load_startup_services;
    use crate::storage::{open_memory_connection, PROFILE_SCHEMA};

    #[test]
    fn load_startup_services_reads_profile_data_and_tolerates_missing_permissions_table() {
        let conn = open_memory_connection(&PROFILE_SCHEMA).unwrap();
        crate::privacy::permissions::set(&conn, "https://example.org", "camera", false).unwrap();
        conn.execute(
            "INSERT INTO site_settings (host, key, value) VALUES ('example.org', ?1, '80')",
            [crate::browser::volume::SITE_VOLUME_KEY],
        )
        .unwrap();
        let loaded = load_startup_services(&conn);
        assert_eq!(
            loaded
                .permissions
                .get("camera")
                .and_then(|sites| sites.get("https://example.org")),
            Some(&false)
        );
        assert_eq!(
            loaded
                .site_prefs
                .as_ref()
                .and_then(|(_, v, _)| v.get("example.org")),
            Some(&80)
        );

        // Even if the site_permissions table fails to read, filter and site prefs still load.
        conn.execute_batch("DROP TABLE site_permissions;").unwrap();
        let degraded = load_startup_services(&conn);
        assert!(degraded.permissions.is_empty());
        assert!(degraded.filter.is_some());
        assert_eq!(
            degraded
                .site_prefs
                .as_ref()
                .and_then(|(_, v, _)| v.get("example.org")),
            Some(&80)
        );
    }

    #[test]
    fn load_startup_services_skips_invalid_site_prefs_and_loads_filter() {
        let conn = open_memory_connection(&PROFILE_SCHEMA).unwrap();
        conn.execute(
            "INSERT INTO settings (key, value) VALUES (?1, '||ads.example^')",
            [crate::privacy::CUSTOM_RULES_KEY],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO site_settings (host, key, value) VALUES ('good.example', ?1, '125')",
            [crate::browser::volume::SITE_VOLUME_KEY],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO site_settings (host, key, value) VALUES ('bad.example', ?1, 'not-a-number')",
            [crate::browser::volume::SITE_VOLUME_KEY],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO site_settings (host, key, value) VALUES ('badzoom.example', ?1, '-1.0')",
            [crate::browser::SITE_ZOOM_KEY],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO site_settings (host, key, value) VALUES ('off.example', ?1, 'off')",
            [crate::privacy::SITE_PROTECTION_KEY],
        )
        .unwrap();
        let loaded = load_startup_services(&conn);
        let (rules, sites_off, _) = loaded.filter.unwrap();
        assert_eq!(rules, "||ads.example^");
        assert_eq!(sites_off, vec!["off.example"]);
        let (zoom, volume, muted) = loaded.site_prefs.unwrap();
        assert!(zoom.is_empty());
        assert!(muted.is_empty());
        assert_eq!(volume.get("good.example"), Some(&125));
        assert!(!volume.contains_key("bad.example"));
    }

    #[test]
    fn load_startup_services_enforces_zoom_and_volume_boundaries() {
        let conn = open_memory_connection(&PROFILE_SCHEMA).unwrap();
        for (host, key, value) in [
            ("v0.example", crate::browser::volume::SITE_VOLUME_KEY, "0"),
            (
                "v300.example",
                crate::browser::volume::SITE_VOLUME_KEY,
                "300",
            ),
            (
                "v301.example",
                crate::browser::volume::SITE_VOLUME_KEY,
                "301",
            ),
            ("zmin.example", crate::browser::SITE_ZOOM_KEY, "0.25"),
            ("zmax.example", crate::browser::SITE_ZOOM_KEY, "5.0"),
            ("zover.example", crate::browser::SITE_ZOOM_KEY, "5.1"),
            ("znan.example", crate::browser::SITE_ZOOM_KEY, "NaN"),
        ] {
            conn.execute(
                "INSERT INTO site_settings (host, key, value) VALUES (?1, ?2, ?3)",
                [host, key, value],
            )
            .unwrap();
        }
        conn.execute(
            "INSERT INTO site_settings (host, key, value) VALUES ('muted.example', ?1, '1')",
            [crate::browser::SITE_MUTE_KEY],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO site_settings (host, key, value) VALUES ('notmuted.example', ?1, '0')",
            [crate::browser::SITE_MUTE_KEY],
        )
        .unwrap();
        let loaded = load_startup_services(&conn);
        let (zoom, volume, muted) = loaded.site_prefs.unwrap();
        assert!(muted.contains("muted.example"));
        assert!(!muted.contains("notmuted.example"));
        assert_eq!(volume.get("v0.example"), Some(&0));
        assert_eq!(volume.get("v300.example"), Some(&300));
        assert!(!volume.contains_key("v301.example"));
        assert_eq!(zoom.get("zmin.example"), Some(&0.25));
        assert_eq!(zoom.get("zmax.example"), Some(&5.0));
        assert!(!zoom.contains_key("zover.example"));
        assert!(!zoom.contains_key("znan.example"));
    }
}
