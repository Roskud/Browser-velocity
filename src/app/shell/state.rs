//! Application state shared by every window of the running profile.

use std::{collections::HashMap, path::PathBuf, sync::Arc, time::Instant};

use serde_json::{json, Value};
use tao::{event_loop::EventLoopProxy, window::WindowId};

use super::UserEvent;
use crate::{
    app::{
        args::Args,
        paths::{default_download_dir, AppPaths, ProfilePaths},
    },
    navigation::{
        internal::{self, UrlFlavor},
        InternalPage, SearchEngine,
    },
    performance::Metrics,
    profiles::Profile,
    security::SecretVault,
    settings::{Settings, Theme},
    storage::Db,
    tabs::DEFAULT_CONTEXT,
    ui::ipc::CmdResult,
    webview::{
        args::{build_browser_args, BrowserArgsConfig, NetworkMode},
        events::{ViewEvent, ViewId},
        host::{ContentSettings, NetContext, ViewSink},
    },
};

/// Sends the reply to an IPC request from any thread.
#[derive(Clone)]
pub struct Responder {
    proxy: EventLoopProxy<UserEvent>,
    window: WindowId,
    view: ViewId,
    token: String,
    id: u64,
}

impl Responder {
    pub fn send(self, result: CmdResult) {
        let _ = self.proxy.send_event(UserEvent::Reply {
            window: self.window,
            view: self.view,
            token: self.token,
            id: self.id,
            result,
        });
    }
}

/// Things a window asks the application to do on its behalf.
#[derive(Debug, Clone, PartialEq)]
pub enum AppAction {
    NewWindow {
        private: bool,
        urls: Vec<String>,
    },
    CloseWindow(WindowId),
    /// Start another process for a different profile.
    OpenProfile(String),
    /// Relaunch the browser (restoring the session).
    Restart,
    /// A setting changed: refresh every window.
    SettingsChanged {
        keys: Vec<String>,
    },
    /// Bookmarks changed: refresh bookmark state in every window.
    BookmarksChanged,
    /// Downloads changed: refresh download indicators.
    DownloadsChanged,
    /// The whole history was cleared: what the running browser still
    /// remembers of it goes too.
    HistoryCleared,
    /// Hosts were added to the content filter: open views start watching
    /// requests to them.
    FilterDomainsAdded(Vec<String>),
    /// Pause, resume or cancel a running download (by database row).
    ControlDownload {
        row: i64,
        action: crate::webview::host::DownloadAction,
    },
    /// Close a window even though it has running downloads.
    ForceCloseWindow(WindowId),
    /// Reopen the tabs of the previous run in this window.
    RestorePreviousSession(WindowId),
    Quit,
}

pub struct Core {
    /// Posts events to the UI thread.
    pub events: EventLoopProxy<UserEvent>,
    /// Velocity Proxy Manager.
    pub proxy: crate::proxy::service::ProxyService,
    pub args: Args,
    pub paths: AppPaths,
    pub profile: Profile,
    pub profile_paths: ProfilePaths,
    pub db: Db,
    pub global_db: Db,
    pub settings: Settings,
    pub flavor: UrlFlavor,
    pub vault: Arc<dyn SecretVault>,
    pub metrics: Metrics,
    /// Network contexts (WebView2 environments) by name.
    pub contexts: HashMap<String, NetContext>,
    next_view_id: ViewId,
    /// Effective UI language ("en" / "ru").
    pub language: String,
    /// Favicons by host (data URLs), a bounded in-memory cache backed by the
    /// profile database.
    pub favicons: HashMap<String, String>,
    /// Cached children of the bookmarks bar.
    pub bookmarks_bar: Vec<Value>,
    /// Counts changes of the bookmarks bar - its items or their sites'
    /// icons: the toolbar is sent the bar (and the icons, apart from the
    /// items) only when it changed, not with every state.
    pub bookmarks_rev: u64,
    /// Are there bookmarks outside the bar? Then the bar offers the folder
    /// that holds them.
    pub bookmarks_other: bool,
    /// Network mode of the default context for this run.
    pub default_network: NetworkMode,
    pub started: Instant,
    /// Actions queued by windows, drained by the application.
    pub actions: Vec<AppAction>,
    /// Settings changed in a way that needs a restart to apply.
    pub restart_pending: bool,
    /// Whether the operating system asks applications for a dark look. It
    /// decides how the "system" theme comes out.
    pub system_dark: bool,
    /// Ordinary tabs are not loaded until the browser has been restarted
    /// (see `ProxyService::route_paused`).
    pub route_paused: bool,
    /// A tab was shown and is still to receive the keyboard focus.
    pub focus_pending: bool,
    /// A tab switch left the previous tab's view shown underneath the new
    /// one; it is hidden a moment later.
    pub views_to_hide: bool,
    /// A view has request filters still to register with the engine.
    pub filter_work: bool,
    /// A window used its spare view (or lost it): prepare another one when
    /// the application is idle.
    pub spare_wanted: bool,
    /// Data that was to be cleared when the previous run exited, when that
    /// run did not get to exit cleanly. Cleared before the first tab of this
    /// run is created.
    pub pending_exit_clear: Option<crate::webview::host::DataKinds>,
    /// Running downloads: row id -> (received, total) bytes.
    pub downloads_live: HashMap<i64, (i64, i64)>,
    /// Stored site permission decisions: (origin, kind) -> allow.
    pub permissions: HashMap<(String, String), bool>,
    /// The content filter shared by every web view of the profile.
    pub filter: Arc<crate::privacy::FilterShared>,
    /// The user's own filter rules, as typed.
    pub custom_rules: String,
    /// Where other browsers keep their data (see `crate::migration`).
    pub migration_roots: crate::migration::Roots,
    /// The profiles of other browsers the latest search found.
    pub migration: crate::migration::SourceRegistry,
    /// An import from another browser is under way.
    pub migration_running: bool,
    /// The cookies of an import still to be handed to the engine.
    pub cookie_job: Option<crate::migration::commands::CookieJob>,
    /// The web engine runs with extensions allowed: an extension was
    /// enabled when the browser started, or the command line asked. It
    /// cannot be changed while the engine runs.
    pub extensions_allowed: bool,
    /// What the engine would not do with an extension at the last time it
    /// was told what to run, by identifier, in its own words.
    pub extension_problems: HashMap<String, String>,
    /// The installed extensions as the engines should have them.
    pub extensions_wanted: Vec<crate::extensions::store::Wanted>,
    /// The installed extensions as the extensions page lists them, by name:
    /// what the toolbar and its extensions menu show.
    pub extensions_installed: Vec<crate::extensions::store::Installed>,
    /// A fingerprint of the extension icons the toolbars were last sent.
    pub extension_icons_sent: u64,
    /// The number the last download was recorded under: the next one is
    /// numbered at once, and written down without the window waiting.
    pub last_download_id: i64,
    /// A package the extensions page is sending, piece by piece.
    pub extension_upload: Option<crate::extensions::commands::Upload>,
    /// Packages that were read, waiting for the user to say yes or no, by
    /// ticket.
    pub extension_pending: crate::extensions::Offers<crate::extensions::commands::Pending>,
    /// What the last check for a newer version found (if one was made).
    pub update_last: Option<crate::update::UpdateStatus>,
    /// Whether a check for a newer version has already been made this run.
    pub update_checked: bool,
}

/// Maximum number of favicons kept in memory.
const FAVICON_CACHE_LIMIT: usize = 512;

impl Core {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        events: EventLoopProxy<UserEvent>,
        args: Args,
        paths: AppPaths,
        profile: Profile,
        profile_paths: ProfilePaths,
        db: Db,
        global_db: Db,
        settings: Settings,
        metrics: Metrics,
    ) -> Core {
        let language = resolve_language(&settings.language);
        let default_network = match settings.proxy_mode {
            crate::proxy::config::ProxyMode::System => NetworkMode::System,
            _ => NetworkMode::Direct,
        };
        Core {
            events,
            proxy: crate::proxy::service::ProxyService::new(),
            args,
            paths,
            profile,
            profile_paths,
            db,
            global_db,
            settings,
            flavor: UrlFlavor::current(),
            vault: crate::security::platform_vault(),
            metrics,
            contexts: HashMap::new(),
            next_view_id: 1,
            language,
            favicons: HashMap::new(),
            bookmarks_bar: Vec::new(),
            bookmarks_rev: 0,
            bookmarks_other: false,
            default_network,
            started: Instant::now(),
            actions: Vec::new(),
            restart_pending: false,
            system_dark: super::platform::system_prefers_dark(),
            route_paused: false,
            focus_pending: false,
            views_to_hide: false,
            filter_work: false,
            spare_wanted: false,
            pending_exit_clear: None,
            downloads_live: HashMap::new(),
            permissions: HashMap::new(),
            filter: Arc::new(crate::privacy::FilterShared::default()),
            custom_rules: String::new(),
            migration_roots: crate::migration::Roots::of_this_user(),
            migration: crate::migration::SourceRegistry::default(),
            migration_running: false,
            cookie_job: None,
            extensions_allowed: false,
            extension_problems: HashMap::new(),
            extensions_wanted: Vec::new(),
            extensions_installed: Vec::new(),
            extension_icons_sent: 0,
            last_download_id: 0,
            extension_upload: None,
            extension_pending: crate::extensions::commands::offers(),
            update_last: None,
            update_checked: false,
        }
    }

    pub fn allocate_view_id(&mut self) -> ViewId {
        let id = self.next_view_id;
        self.next_view_id += 1;
        id
    }

    /// Event sink for a WebView: posts its events to the event loop.
    pub fn sink(&self, window: WindowId, view: ViewId) -> ViewSink {
        let events = self.events.clone();
        ViewSink::new(move |event: ViewEvent| {
            let _ = events.send_event(UserEvent::View {
                window,
                view,
                event,
            });
        })
    }

    pub fn responder(&self, window: WindowId, view: ViewId, token: &str, id: u64) -> Responder {
        Responder {
            proxy: self.events.clone(),
            window,
            view,
            token: token.to_string(),
            id,
        }
    }

    /// Runs `work` on the database worker and replies with its result.
    pub fn db_reply<F>(&self, responder: Responder, work: F)
    where
        F: FnOnce(&mut rusqlite::Connection) -> CmdResult + Send + 'static,
    {
        self.db.spawn(
            move |conn| Ok(work(conn)),
            move |result| {
                responder.send(match result {
                    Ok(reply) => reply,
                    Err(err) => Err(err.into()),
                })
            },
        );
    }

    /// Runs `work` on the database worker, then `then` on the UI thread.
    pub fn db_then<T, F, G>(&self, work: F, then: G)
    where
        T: Send + 'static,
        F: FnOnce(&mut rusqlite::Connection) -> crate::storage::Result<T> + Send + 'static,
        G: FnOnce(&mut super::App, crate::storage::Result<T>) + Send + 'static,
    {
        let events = self.events.clone();
        self.db.spawn(work, move |result| {
            let _ = events.send_event(UserEvent::Task(Box::new(move |app| then(app, result))));
        });
    }

    /// How windows and views are to look: the theme the user chose and
    /// whether it comes out dark right now.
    pub fn appearance(&self) -> crate::webview::host::Appearance {
        crate::webview::host::Appearance {
            theme: self.settings.theme,
            dark: match self.settings.theme {
                Theme::Dark => true,
                Theme::Light => false,
                Theme::System => self.system_dark,
            },
        }
    }

    /// Query string that carries the UI configuration to a UI document.
    pub fn ui_query(&self, private: bool) -> String {
        let theme = match self.settings.theme {
            Theme::Dark => "dark",
            Theme::Light => "light",
            Theme::System => "system",
        };
        let density = match self.settings.density {
            crate::settings::Density::Comfortable => "comfortable",
            crate::settings::Density::Compact => "compact",
        };
        format!(
            "theme={theme}&accent={}&lang={}&density={density}&frame={}&platform={}{}",
            self.settings.accent,
            self.language,
            if self.native_frame() {
                "native"
            } else {
                "custom"
            },
            if cfg!(windows) { "windows" } else { "other" },
            if private { "&private=1" } else { "" },
        )
    }

    /// UI configuration pushed to documents when appearance settings change.
    pub fn ui_config(&self) -> Value {
        json!({
            "theme": self.settings.theme,
            "accent": self.settings.accent,
            "density": self.settings.density,
            "lang": self.language,
        })
    }

    pub fn native_frame(&self) -> bool {
        // The development shell always uses the system frame.
        self.args.native_frame || self.settings.native_window_frame || !cfg!(windows)
    }

    /// Platform URL to load for a display URL (`velocity://...` or a web URL).
    ///
    /// Every navigation the browser starts by itself gets its URL here, so
    /// this is also where it is decided whether the browser may load the
    /// address at all (see [`crate::navigation::browser_may_load`]). An
    /// address that does not qualify - text a page managed to get into a
    /// menu, the saved session or the closed-tab list - is replaced by the
    /// new tab page instead of being loaded with the browser's rights.
    pub fn to_platform_url(&self, display: &str, private: bool) -> String {
        if let Some((page, section)) = internal::parse_display(display) {
            return internal::platform_url(self.flavor, page, &section, &self.ui_query(private));
        }
        if self.is_offered_extension_page(display) {
            return display.to_string();
        }
        if crate::navigation::browser_may_load(display, self.settings.file_urls_enabled) {
            return display.to_string();
        }
        let length = display.len();
        tracing::warn!(
            length,
            "an address the browser may not load by itself was replaced by the new tab page"
        );
        internal::platform_url(
            self.flavor,
            InternalPage::NewTab,
            "",
            &self.ui_query(private),
        )
    }

    /// Is `url` a page of an extension that the browser itself opens: the
    /// settings page or the toolbar page of an extension that is installed
    /// and runs - that address exactly, with nothing appended. Whoever gets
    /// the browser to open such an address gets no more than the user
    /// opening that page from the list of extensions.
    pub fn is_offered_extension_page(&self, url: &str) -> bool {
        let Some(id) = crate::extensions::id::extension_of_url(url) else {
            return false;
        };
        self.extensions_allowed
            && !self.extensions_held()
            && self.extensions_wanted.iter().any(|extension| {
                extension.id == id
                    && extension.enabled
                    && extension
                        .pages()
                        .any(|page| crate::extensions::id::page_url(id, page) == url)
            })
    }

    /// The window of extension `id` - the page its manifest names for its
    /// toolbar button - if the browser may open it now.
    pub fn extension_popup_url(&self, id: &str) -> Option<String> {
        let page = self
            .extensions_wanted
            .iter()
            .find(|extension| extension.id == id && extension.enabled)?
            .popup_page
            .as_ref()?;
        let url = crate::extensions::id::page_url(id, page);
        self.is_offered_extension_page(&url).then_some(url)
    }

    /// Display URL for a platform URL reported by a WebView.
    pub fn to_display_url(&self, platform: &str) -> String {
        internal::platform_to_display(self.flavor, platform)
    }

    pub fn internal_page_url(&self, page: InternalPage, private: bool) -> String {
        internal::platform_url(self.flavor, page, "", &self.ui_query(private))
    }

    pub fn search_engine(&self) -> SearchEngine {
        SearchEngine::from_settings(&self.settings)
    }

    /// What the page context menu depends on: language, search engine and
    /// the proxies a link can be opened through (favorites first).
    pub fn menu_config(&self) -> crate::browser::context_menu::MenuConfig {
        let mut proxies: Vec<_> = self.proxy.profiles().iter().collect();
        proxies.sort_by_key(|proxy| !proxy.favorite);
        crate::browser::context_menu::MenuConfig {
            language: self.language.clone(),
            search_engine: self.search_engine().name_in(&self.language),
            proxies: proxies
                .into_iter()
                .map(|proxy| (proxy.id, proxy.name.clone()))
                .collect(),
            private_window: true,
        }
    }

    pub fn download_dir(&self) -> PathBuf {
        if !self.settings.download_dir.is_empty() {
            return PathBuf::from(&self.settings.download_dir);
        }
        default_download_dir().unwrap_or_else(|| self.profile_paths.dir().join("downloads"))
    }

    pub fn content_settings(&self) -> ContentSettings {
        ContentSettings {
            devtools: self.settings.devtools_enabled,
            file_urls: self.settings.file_urls_enabled,
            general_autofill: self.settings.general_autofill,
            password_autosave: self.settings.password_autosave,
            appearance: self.appearance(),
            download_dir: self.download_dir(),
            block_notification_requests: self.settings.block_notification_requests,
            filter: self.filter.clone(),
            tracking: self.settings.tracking_prevention,
        }
    }

    /// Network mode a context uses.
    pub fn network_mode(&mut self, context: &str) -> NetworkMode {
        if context == DEFAULT_CONTEXT {
            self.default_network.clone()
        } else {
            self.proxy.context_network(context)
        }
    }

    /// Makes sure the named network context exists.
    pub fn ensure_context(&mut self, name: &str) -> Result<(), String> {
        if self.contexts.contains_key(name) {
            return Ok(());
        }
        let network = self.network_mode(name);
        let config = if name == DEFAULT_CONTEXT {
            crate::webview::args::default_context_config(&self.settings, network.clone())
        } else {
            BrowserArgsConfig {
                network: network.clone(),
                webrtc: self.settings.webrtc_policy,
                // A tab bound to a proxy is always strict, whatever the
                // kill switch says for the default route.
                kill_switch: true,
                hardware_acceleration: self.settings.hardware_acceleration,
            }
        };
        let browser_args = build_browser_args(&config).map_err(|err| err.to_string())?;
        let gateway_port = match network {
            NetworkMode::Gateway { port } => Some(port),
            _ => None,
        };
        let data_dir = self.profile_paths.webview_dir(name);
        tracing::info!(
            context = name,
            args = %crate::webview::args::args_for_log(&browser_args),
            "creating network context"
        );
        self.contexts.insert(
            name.to_string(),
            NetContext::new(
                name,
                data_dir,
                browser_args,
                gateway_port,
                self.extensions_allowed,
            ),
        );
        if self.extensions_allowed {
            // Carried out when the first view of the context is created.
            self.plan_extensions(name, None);
        }
        Ok(())
    }

    pub fn default_context(&mut self) -> Result<&mut NetContext, String> {
        self.ensure_context(DEFAULT_CONTEXT)?;
        self.contexts
            .get_mut(DEFAULT_CONTEXT)
            .ok_or_else(|| "default context missing".to_string())
    }

    pub fn remember_favicon(&mut self, host: &str, data_url: &str, persist: bool) {
        if host.is_empty() || data_url.len() > 200_000 {
            return;
        }
        if self.favicons.len() >= FAVICON_CACHE_LIMIT && !self.favicons.contains_key(host) {
            if let Some(evict) = self.favicons.keys().next().cloned() {
                self.favicons.remove(&evict);
            }
        }
        let previous = self.favicons.insert(host.to_string(), data_url.to_string());
        // A site on the bookmarks bar has a new icon: the bar is sent again,
        // by every window that shows it (see `BrowserWindow::flush`).
        if previous.as_deref() != Some(data_url)
            && self.bookmarks_bar.iter().any(|item| {
                item["url"]
                    .as_str()
                    .is_some_and(|url| crate::navigation::host_of(url) == host)
            })
        {
            self.bookmarks_rev += 1;
        }
        if persist {
            let (host, data) = (host.to_string(), data_url.to_string());
            self.db.execute("store favicon", move |conn| {
                conn.execute(
                    "INSERT INTO favicons (host, data, updated_at) VALUES (?1, ?2, ?3)
                     ON CONFLICT(host) DO UPDATE SET data = excluded.data, updated_at = excluded.updated_at",
                    rusqlite::params![host, data, crate::storage::now_ms()],
                )?;
                Ok(())
            });
        }
    }

    pub fn favicon_for_url(&self, url: &str) -> Option<&String> {
        self.favicons.get(&crate::navigation::host_of(url))
    }

    /// The icons of the sites on the bookmarks bar, by host.
    pub fn bookmark_icons(&self) -> Value {
        let icons: serde_json::Map<String, Value> = self
            .bookmarks_bar
            .iter()
            .filter_map(|item| item["url"].as_str())
            .filter_map(|url| {
                let host = crate::navigation::host_of(url);
                let icon = self.favicons.get(&host)?.clone();
                Some((host, Value::String(icon)))
            })
            .collect();
        Value::Object(icons)
    }

    pub fn queue(&mut self, action: AppAction) {
        self.actions.push(action);
    }

    /// Runs `task` on the UI thread with the whole application, after the
    /// current event has been handled. For work a single window cannot do.
    pub fn post(&self, task: impl FnOnce(&mut super::App) + Send + 'static) {
        let _ = self.events.send_event(UserEvent::Task(Box::new(task)));
    }
}

/// The language pages are translated into: the one chosen, else the
/// language of Windows, else the language of the interface.
pub fn translate_target(settings: &crate::settings::Settings, ui_language: &str) -> String {
    if !settings.translate_target.is_empty() {
        return settings.translate_target.clone();
    }
    crate::translate::primary_language(&system_language())
        .unwrap_or_else(|| ui_language.to_string())
}

/// Resolves the "auto" language setting from the system locale.
pub fn resolve_language(setting: &str) -> String {
    match setting {
        "ru" => "ru".into(),
        "en" => "en".into(),
        _ => {
            if system_language().to_ascii_lowercase().starts_with("ru") {
                "ru".into()
            } else {
                "en".into()
            }
        }
    }
}

#[cfg(windows)]
fn system_language() -> String {
    use windows::Win32::Globalization::GetUserDefaultLocaleName;
    // LOCALE_NAME_MAX_LENGTH
    let mut buffer = [0u16; 85];
    // SAFETY: the buffer is valid for the declared length.
    let len = unsafe { GetUserDefaultLocaleName(&mut buffer) };
    if len > 1 {
        String::from_utf16_lossy(&buffer[..(len as usize - 1)])
    } else {
        String::new()
    }
}

#[cfg(not(windows))]
fn system_language() -> String {
    std::env::var("LC_ALL")
        .or_else(|_| std::env::var("LC_MESSAGES"))
        .or_else(|_| std::env::var("LANG"))
        .unwrap_or_default()
}
