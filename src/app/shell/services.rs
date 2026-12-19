//! Services of the running profile that windows and command handlers use:
//! proxy status, downloads summary, site permissions, application info.

use std::{collections::HashMap, time::Instant};

use serde_json::{json, Value};
use tao::window::WindowId;

use super::Core;
use crate::{browser::window::BrowserWindow, privacy::permissions, tabs::Tab};

pub use crate::proxy::service::RouteSummary;

impl Core {
    /// Starts background services (called once, before the first window).
    pub fn start_services(&mut self) {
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
        let permissions = self
            .db
            .call(|conn| permissions::list(conn))
            .unwrap_or_default();
        self.permissions = permissions
            .into_iter()
            .map(|p| ((p.origin, p.kind), p.allow))
            .collect();
        self.load_filter();
        self.load_site_zoom();
        self.load_site_volume();
    }

    /// Loads the volume chosen for each site.
    fn load_site_volume(&mut self) {
        let loaded = self.db.call(|conn| {
            let mut stmt = conn.prepare("SELECT host, value FROM site_settings WHERE key = ?1")?;
            let rows = stmt
                .query_map([crate::browser::volume::SITE_VOLUME_KEY], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        });
        match loaded {
            Ok(rows) => {
                self.site_volume = rows
                    .into_iter()
                    .filter_map(|(host, value)| {
                        let percent = value.parse::<u16>().ok()?;
                        crate::browser::volume::valid_site_volume(percent)
                            .then_some((host, percent))
                    })
                    .collect();
            }
            Err(err) => tracing::error!(%err, "cannot load the volume of sites"),
        }
    }

    /// Loads the zoom chosen for each site.
    fn load_site_zoom(&mut self) {
        let loaded = self.db.call(|conn| {
            let mut stmt = conn.prepare("SELECT host, value FROM site_settings WHERE key = ?1")?;
            let rows = stmt
                .query_map([crate::browser::SITE_ZOOM_KEY], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        });
        match loaded {
            Ok(rows) => {
                self.site_zoom = rows
                    .into_iter()
                    .filter_map(|(host, value)| {
                        let zoom = value.parse::<f64>().ok()?;
                        crate::browser::valid_site_zoom(zoom).then_some((host, zoom))
                    })
                    .collect();
            }
            Err(err) => tracing::error!(%err, "cannot load the zoom of sites"),
        }
    }

    /// Loads the user's filter rules and the sites where blocking is off.
    fn load_filter(&mut self) {
        use crate::privacy::{CUSTOM_RULES_KEY, SITE_PROTECTION_KEY};
        let loaded = self.db.call(|conn| {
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
        });
        match loaded {
            Ok((rules, sites, lists)) => {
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
            Err(err) => tracing::error!(%err, "cannot load the content filter settings"),
        }
        self.filter.set_enabled(self.settings.adblock_enabled);
    }

    /// Loads caches and runs deferred extension store maintenance that are not
    /// needed for the first paint.
    pub fn load_startup_caches(&mut self) {
        let extensions_root = crate::extensions::store::root_of(self.profile_paths.dir());
        self.db_then(
            move |conn| {
                let mut stmt = conn.prepare(
                    "SELECT host, data FROM favicons ORDER BY updated_at DESC LIMIT 400",
                )?;
                let rows = stmt
                    .query_map([], |row| {
                        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                let maintenance =
                    crate::extensions::store::run_deferred_maintenance(conn, &extensions_root)
                        .unwrap_or_else(|err| {
                            tracing::warn!(%err, "deferred extension maintenance failed");
                            Default::default()
                        });
                Ok((rows, maintenance))
            },
            |app, result| {
                if let Ok((rows, maintenance)) = result {
                    // Oldest first, so the most recently updated of these
                    // ends up least likely to be evicted first.
                    for (host, data) in rows.into_iter().rev() {
                        app.core.remember_loaded_favicon(host, data);
                    }
                    if maintenance.removed_dirs > 0 {
                        tracing::debug!(
                            removed = maintenance.removed_dirs,
                            "deferred extension garbage collected"
                        );
                    }
                    if let Some((installed, wanted)) = maintenance.refreshed {
                        app.core.extensions_installed = installed;
                        app.core.extensions_wanted = wanted;
                    }
                    // The bookmarks bar shows them too.
                    app.core.bookmarks_rev += 1;
                    for win in app.windows.values_mut() {
                        win.fill_cached_tab_icons(&app.core);
                        win.mark_dirty();
                    }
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
                received += download.received;
                total += download.total;
            }
        }
        json!({
            "active": active,
            "progress": if total > 0 { Some(received as f64 / total as f64) } else { None },
        })
    }

    /// Stored decision for a site permission, if any.
    pub fn permission_for(&self, origin: &str, kind: &str) -> Option<bool> {
        self.permissions
            .get(&(origin.to_string(), kind.to_string()))
            .copied()
    }

    pub fn remember_permission(&mut self, origin: &str, kind: &str, allow: bool) {
        if !permissions::is_known_kind(kind) {
            return;
        }
        self.permissions
            .insert((origin.to_string(), kind.to_string()), allow);
        let (origin, kind) = (origin.to_string(), kind.to_string());
        self.db.execute("store permission", move |conn| {
            permissions::set(conn, &origin, &kind, allow).map(|_| ())
        });
    }

    pub fn forget_permission(&mut self, origin: &str, kind: Option<&str>) {
        match kind {
            Some(kind) => {
                self.permissions
                    .remove(&(origin.to_string(), kind.to_string()));
            }
            None => self.permissions.retain(|(o, _), _| o != origin),
        }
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
