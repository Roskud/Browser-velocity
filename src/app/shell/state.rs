//! Application state shared by every window of the running profile.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::PathBuf,
    sync::Arc,
    time::Instant,
};

use serde_json::{json, Value};
use tao::{event_loop::EventLoopProxy, window::WindowId};

use crate::tabs::TabId;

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
    /// Partial history changed: refresh open history pages in regular windows.
    HistoryChanged,
    /// Downloads changed: refresh download indicators.
    DownloadsChanged {
        private: bool,
    },
    DownloadProgress(i64),
    /// Hosts were added to the content filter: open views start watching
    /// requests to them.
    FilterDomainsAdded(Vec<String>),
    /// Windows of extensions' own (`extension_windows`): bridge pages to
    /// open or windows asked for, which need the event loop.
    ExtensionWindows,
    /// A tab of window `from` is being dragged off its strip, at a point of
    /// the screen (physical pixels), or no longer (`None`): the window whose
    /// tabs are there shows where it would go.
    TabDragHint {
        from: WindowId,
        at: Option<(i32, i32)>,
    },
    /// A tab was pulled off its strip with the button still down: it goes
    /// to a window of its own at once, which follows the pointer until the
    /// button is let go (onto another window's tabs: it goes there).
    TearOffTab {
        from: WindowId,
        tab: TabId,
        /// The pointer, in physical pixels of the screen.
        at: (i32, i32),
    },
    /// Move a tab to another window, or to a new one.
    MoveTab {
        from: WindowId,
        tab: TabId,
        to: TabDestination,
    },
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
    /// Quit even though a window has running downloads.
    ForceQuit,
}

/// One of the browser's windows, as a tab's menu names it.
#[derive(Debug, Clone)]
pub struct WindowEntry {
    pub serial: u64,
    pub id: WindowId,
    pub private: bool,
    /// The title of its active tab.
    pub title: String,
    pub tabs: usize,
}

/// Where a moved tab goes.
#[derive(Debug, Clone, PartialEq)]
pub enum TabDestination {
    /// A new window, its top left corner near this point of the screen
    /// (physical pixels), or where Windows puts it.
    NewWindow { at: Option<(i32, i32)> },
    /// Another window, at this place among its tabs.
    Window { id: WindowId, index: usize },
}

/// Capture the target before the event loop can change focus or switch tabs.
pub struct ExtensionClick {
    pub requested: Instant,
    pub extension: String,
    pub context: String,
    pub tab: Value,
}

impl ExtensionClick {
    pub fn from_tab(extension: String, tab: &crate::tabs::Tab) -> Self {
        let details = if tab.url.starts_with("http://") || tab.url.starts_with("https://") {
            json!({ "url": tab.url, "title": tab.title, "active": true })
        } else {
            json!({ "active": true })
        };
        Self {
            requested: Instant::now(),
            extension,
            context: tab.context.clone(),
            tab: details,
        }
    }
}

/// A download under way, as the toolbar's indicator counts it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LiveDownload {
    pub received: i64,
    /// -1 when the size is unknown.
    pub total: i64,
    /// Made in a private window: counted only in private windows.
    pub private: bool,
    /// Last time progress was persisted to SQLite (throttled for active transfers).
    pub last_persisted: Option<Instant>,
    /// Last persisted state so transitions (pause/resume/interrupt) write immediately.
    pub last_state: Option<crate::downloads::DownloadState>,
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
    pub favicons: HashMap<String, Arc<str>>,
    /// Hosts in `favicons`, oldest-remembered first: what `remember_favicon`
    /// evicts from once the cache is full.
    favicon_order: VecDeque<String>,
    /// Hosts already probed in the background for `/favicon.ico` this session
    /// (bounded so each missing bookmark/shortcut host is tried at most once).
    favicon_probed: std::collections::HashSet<String>,
    /// Cached children of the bookmarks bar.
    pub bookmarks_bar: Vec<crate::bookmarks::view::MenuItem>,
    pub bookmarks_more: bool,
    /// Counts changes of the bookmarks bar - its items or their sites'
    /// icons: the toolbar is sent the bar (and the icons, apart from the
    /// items) only when it changed, not with every state.
    pub bookmarks_rev: u64,
    /// The bar's first database query completed successfully, even if empty.
    pub bookmarks_loaded: bool,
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
    /// What is on screen is to be drawn anew shortly (see `REDRAW_DELAY`).
    pub redraw_wanted: bool,
    /// A view has request filters still to register with the engine.
    pub filter_work: bool,
    /// A window used its spare view (or lost it): prepare another one when
    /// the application is idle.
    pub spare_wanted: bool,
    /// Data that was to be cleared when the previous run exited, when that
    /// run did not get to exit cleanly. Cleared before the first tab of this
    /// run is created.
    pub pending_exit_clear: Option<crate::webview::host::DataKinds>,
    /// Running downloads: row id -> bytes so far and in all, and whether a
    /// private window made it.
    pub downloads_live: HashMap<i64, LiveDownload>,
    /// Stored site permission decisions: kind -> (origin -> allow).
    pub permissions: HashMap<String, HashMap<String, bool>>,
    pub pending_permissions: Vec<Arc<crate::privacy::permissions::Change>>,
    /// The content filter shared by every web view of the profile.
    pub filter: Arc<crate::privacy::FilterShared>,
    /// The user's own filter rules, as typed.
    pub custom_rules: String,
    /// The filter lists switched on, and what is known of them.
    pub filter_lists: crate::privacy::lists::ListsState,
    /// Filter lists being fetched now.
    pub filter_lists_fetching: HashSet<&'static str>,
    /// The zoom chosen for each site (host) that is not at 100%: a page of
    /// the site opens at it, as in other browsers.
    pub site_zoom: std::collections::HashMap<String, f64>,
    /// The volume chosen for each site (see `browser::volume`).
    pub site_volume: std::collections::HashMap<String, u16>,
    /// Hosts permanently muted by the user (`SITE_MUTE_KEY`).
    pub site_muted: HashSet<String>,
    /// Recently deleted bookmarks/folder subtrees kept in memory for undo.
    pub bookmark_undo: Vec<(u64, crate::bookmarks::DeletedBookmark)>,
    pub next_bookmark_undo: u64,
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
    /// Extensions by network context that have their bridge
    /// page for windows of their own (`crate::extensions::windows`): their
    /// pages in Velocity's views get `chrome.windows`.
    pub windowed_extensions: std::collections::HashMap<String, std::collections::HashSet<String>>,
    /// Views of tabs moved to another window than the one they were made
    /// in, and that window: their events, still posted under the old one,
    /// are taken there.
    pub view_windows: HashMap<ViewId, WindowId>,
    /// The browser's windows while there is more than one: where a tab's
    /// menu offers to move it.
    pub window_list: Vec<WindowEntry>,
    /// Sites tried over HTTPS first that had none, reached over HTTP in
    /// this run (from ordinary windows): asked for again, they go straight
    /// to HTTP. Kept in memory only, and forgotten with the history.
    pub http_only_hosts: std::collections::HashSet<String>,
    pub history_epoch: crate::history::ClearEpoch,
    /// The installed extensions as the engines should have them.
    pub extensions_wanted: Vec<crate::extensions::store::Wanted>,
    /// The installed extensions as the extensions page lists them, by name:
    /// what the toolbar and its extensions menu show.
    pub extensions_installed: Vec<crate::extensions::store::Installed>,
    /// Advances on install, pin, enable or engine problem changes.
    pub extension_rev: u64,
    /// Extensions whose toolbar button was clicked without a `default_popup`,
    /// waiting for `extension_windows` to dispatch `action.onClicked`.
    pub extension_action_clicks: Vec<(ExtensionClick, Responder)>,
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
    /// Some while one request serves the startup check and all settings windows.
    pub update_waiters: Option<Vec<Responder>>,
    /// The engine's GPU process ended: when last, how many times this run,
    /// and whether the user was offered to turn hardware acceleration off.
    pub gpu_failed_at: Option<std::time::Instant>,
    pub gpu_failures: u32,
    pub gpu_notice_shown: bool,
    /// When the engine's browser process ended lately (see
    /// `browser::window::recovery`).
    pub engine_exits: Vec<std::time::Instant>,
    /// Only the self-test sets it: every network context created from then
    /// on has its engine write a record of its network activity there (see
    /// `webview::net_log`).
    pub engine_net_log_dir: Option<PathBuf>,
    /// Whether the system was short of memory when last looked at (see
    /// `App::relieve_memory`).
    pub memory_short: bool,
    /// When the log was last told that the system is short of memory: at
    /// most once in `MEMORY_WARNING_GAP`, so that a shortage that comes and
    /// goes does not crowd the warnings an error report carries.
    pub memory_warned_at: Option<std::time::Instant>,
    /// Only the self-test sets it: the memory of the system as it is to be
    /// taken instead of the real one, to see what the browser does when
    /// the system is short of it.
    pub memory_stand_in: Option<crate::performance::memory::SystemMemory>,
}

/// Maximum number of favicons kept in memory.
const FAVICON_CACHE_LIMIT: usize = 512;

/// Remembers `data_url` for `host` in `favicons`, evicting the least
/// recently remembered entry from `order` first if it is already at
/// `limit` - a host already in `favicons` is moved to the back of `order`
/// instead of being evicted. Returns `true` when the entry is new or changed;
/// identical updates refresh recency without reallocating `data_url`.
fn remember_in_favicon_cache(
    favicons: &mut HashMap<String, Arc<str>>,
    order: &mut VecDeque<String>,
    limit: usize,
    host: &str,
    data_url: &str,
) -> bool {
    if limit == 0 {
        return false;
    }
    let (exists, unchanged) = match favicons.get_mut(host) {
        Some(existing) => {
            if existing.as_ref() == data_url {
                (true, true)
            } else {
                *existing = data_url.into();
                (true, false)
            }
        }
        None => (false, false),
    };
    let already_newest = exists && order.back().map(String::as_str) == Some(host);
    if !already_newest {
        if exists {
            if let Some(pos) = order.iter().position(|remembered| remembered == host) {
                if let Some(moved) = order.remove(pos) {
                    order.push_back(moved);
                }
            } else {
                order.push_back(host.to_string());
            }
        } else {
            if favicons.len() >= limit {
                if let Some(evict) = order.pop_front() {
                    favicons.remove(&evict);
                }
            }
            order.push_back(host.to_string());
        }
    }
    if !exists {
        favicons.insert(host.to_string(), data_url.into());
    }
    !unchanged
}

/// As [`remember_in_favicon_cache`], but never overwrites a `host` already
/// present - for entries loaded from storage, which must not override one
/// a page has already reported this run.
fn remember_in_favicon_cache_if_absent(
    favicons: &mut HashMap<String, Arc<str>>,
    order: &mut VecDeque<String>,
    limit: usize,
    host: String,
    data_url: String,
) {
    if limit == 0 || favicons.contains_key(&host) {
        return;
    }
    if favicons.len() >= limit {
        if let Some(evict) = order.pop_front() {
            favicons.remove(&evict);
        }
    }
    order.push_back(host.clone());
    favicons.insert(host, data_url.into());
}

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
            favicon_order: VecDeque::new(),
            favicon_probed: std::collections::HashSet::new(),
            bookmarks_bar: Vec::new(),
            bookmarks_more: false,
            bookmarks_rev: 0,
            bookmarks_loaded: false,
            bookmarks_other: false,
            default_network,
            started: Instant::now(),
            actions: Vec::new(),
            restart_pending: false,
            system_dark: super::platform::system_prefers_dark(),
            route_paused: false,
            focus_pending: false,
            redraw_wanted: false,
            views_to_hide: false,
            filter_work: false,
            spare_wanted: false,
            pending_exit_clear: None,
            downloads_live: HashMap::new(),
            permissions: HashMap::new(),
            pending_permissions: Vec::new(),
            filter: Arc::new(crate::privacy::FilterShared::default()),
            custom_rules: String::new(),
            filter_lists: Default::default(),
            filter_lists_fetching: HashSet::new(),
            site_zoom: std::collections::HashMap::new(),
            site_volume: std::collections::HashMap::new(),
            site_muted: HashSet::new(),
            bookmark_undo: Vec::new(),
            next_bookmark_undo: 1,
            migration_roots: crate::migration::Roots::of_this_user(),
            migration: crate::migration::SourceRegistry::default(),
            migration_running: false,
            cookie_job: None,
            extensions_allowed: false,
            extension_problems: HashMap::new(),
            windowed_extensions: std::collections::HashMap::new(),
            view_windows: HashMap::new(),
            window_list: Vec::new(),
            http_only_hosts: std::collections::HashSet::new(),
            history_epoch: Default::default(),
            extensions_wanted: Vec::new(),
            extensions_installed: Vec::new(),
            extension_rev: 0,
            extension_action_clicks: Vec::new(),
            last_download_id: 0,
            extension_upload: None,
            extension_pending: crate::extensions::commands::offers(),
            update_last: None,
            update_checked: false,
            update_waiters: None,
            gpu_failed_at: None,
            gpu_failures: 0,
            gpu_notice_shown: false,
            engine_exits: Vec::new(),
            engine_net_log_dir: None,
            memory_short: false,
            memory_warned_at: None,
            memory_stand_in: None,
        }
    }

    /// Saves a deleted bookmark subtree for undo (bounded to 10 entries).
    pub fn push_bookmark_undo(&mut self, snapshot: crate::bookmarks::DeletedBookmark) -> u64 {
        const LIMIT: usize = 10;
        let id = self.next_bookmark_undo;
        self.next_bookmark_undo = self.next_bookmark_undo.wrapping_add(1).max(1);
        if self.bookmark_undo.len() >= LIMIT {
            self.bookmark_undo.remove(0);
        }
        self.bookmark_undo.push((id, snapshot));
        id
    }

    pub fn take_bookmark_undo(&mut self, id: u64) -> Option<crate::bookmarks::DeletedBookmark> {
        let pos = self
            .bookmark_undo
            .iter()
            .position(|(token, _)| *token == id)?;
        Some(self.bookmark_undo.remove(pos).1)
    }

    /// The memory of the system: the self-test's stand-in, if it set one.
    pub fn system_memory(&self) -> Option<crate::performance::memory::SystemMemory> {
        self.memory_stand_in
            .or_else(crate::performance::memory::system_memory)
    }

    pub fn allocate_view_id(&mut self) -> ViewId {
        let id = crate::webview::events::next_view_id();
        self.next_view_id = id + 1;
        id
    }

    /// Event sink for a WebView: posts its events to the event loop.
    pub fn sink(&self, window: WindowId, view: ViewId) -> ViewSink {
        let events = self.events.clone();
        ViewSink::for_window(view, move |view_id, event: ViewEvent| {
            let _ = events.send_event(UserEvent::View {
                window,
                view: view_id,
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

    /// Runs `work` on the global profile-registry database worker, then `then`
    /// on the UI thread (used when host state must update only on `Ok`).
    pub fn global_db_then<T, F, G>(&self, work: F, then: G)
    where
        T: Send + 'static,
        F: FnOnce(&mut rusqlite::Connection) -> crate::storage::Result<T> + Send + 'static,
        G: FnOnce(&mut super::App, crate::storage::Result<T>) + Send + 'static,
    {
        let events = self.events.clone();
        self.global_db.spawn(work, move |result| {
            let _ = events.send_event(UserEvent::Task(Box::new(move |app| then(app, result))));
        });
    }

    /// How windows and views are to look: the theme the user chose and
    /// whether it comes out dark right now.
    pub fn appearance(&self) -> crate::webview::host::Appearance {
        crate::webview::host::Appearance {
            theme: self.settings.theme,
            website_theme: self.settings.website_theme,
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
            "theme={theme}&accent={}&lang={}&density={density}&frame={}&platform={}&animations={}&floating_tabs={}&surfaces={}&motion={}&{}{}",
            self.settings.accent,
            self.language,
            if self.native_frame() {
                "native"
            } else {
                "custom"
            },
            if cfg!(windows) { "windows" } else { "other" },
            if self.settings.ui_animations { "1" } else { "0" },
            if self.settings.floating_tabs { "1" } else { "0" },
            if self.settings.translucent_surfaces { "1" } else { "0" },
            self.motion(),
            self.look(),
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
            "ui_animations": self.settings.ui_animations,
            "floating_tabs": self.settings.floating_tabs,
            "translucent_surfaces": self.settings.translucent_surfaces,
            "tab_animations": self.settings.tab_animations,
            "popup_animations": self.settings.popup_animations,
            "page_animations": self.settings.page_animations,
            "ui_font_size": self.settings.ui_font_size,
            "corner_style": self.settings.corner_style,
            "tinted_chrome": self.settings.tinted_chrome,
            "tab_close_buttons": self.settings.tab_close_buttons,
            "thin_scrollbars": self.settings.thin_scrollbars,
            "menu_icons": self.settings.menu_icons,
            "newtab_background": self.settings.newtab_background,
            "newtab_clock": self.settings.newtab_clock,
        })
    }

    /// The look the user customized, as query parameters the documents
    /// apply before their first paint (js/lib/boot.js): font size, corners,
    /// tinted chrome, tab close buttons, scrollbars, menu icons and the new
    /// tab backdrop.
    fn look(&self) -> String {
        look_query(&self.settings)
    }

    /// The animations of their own the documents may play, as letters
    /// (t: tabs, p: popups, g: pages); "-" for none. The documents read it
    /// from their address before their first paint.
    fn motion(&self) -> &'static str {
        motion_query(
            self.settings.tab_animations,
            self.settings.popup_animations,
            self.settings.page_animations,
        )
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

    /// The owner explicitly removed link preview and proxy selection from
    /// the page menu. Keep both out even when enabled elsewhere.
    pub fn menu_config(&self) -> crate::browser::context_menu::MenuConfig {
        crate::browser::context_menu::MenuConfig {
            search_engine: self.search_engine().name_in(&self.language),
            proxies: Vec::new(),
            private_window: true,
            new_window: true,
            web_page: false,
            peek: false,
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
            ask_download_location: self.settings.ask_download_location,
            block_notification_requests: self.settings.block_notification_requests,
            filter: self.filter.clone(),
            tracking: self.settings.tracking_prevention,
            password_assist: self.settings.password_autofill
                || self.settings.password_offer_save
                || self.settings.password_suggest,
            page_tools: crate::browser::page_tools::page_script(&self.settings),
            // Installed, not only turned on: turning an extension on or
            // off then makes no tab again (its page loaded once more).
            extensions_run: self.extensions_allowed && !self.extensions_wanted.is_empty(),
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
        let mut browser_args = build_browser_args(&config).map_err(|err| err.to_string())?;
        if let Some(dir) = &self.engine_net_log_dir {
            // The self-test's instrument, after the arguments have been
            // checked: a quoted path is not an argument a user setting makes.
            let file = crate::webview::net_log::file_for(dir, name);
            browser_args.push(' ');
            browser_args.push_str(&crate::webview::net_log::switch(&file));
        }
        let gateway_port = match network {
            NetworkMode::Gateway { port } => Some(port),
            _ => None,
        };
        // Where the front door sends this context's pages (with CEF).
        if let Some(port) = gateway_port {
            crate::proxy::front::route(name, port);
        }
        let data_dir = self.profile_paths.webview_dir(name);
        tracing::info!(
            context = name,
            args = %crate::webview::args::args_for_log(&browser_args),
            "creating network context"
        );
        let mut context = NetContext::new(
            name,
            data_dir,
            browser_args,
            gateway_port,
            self.extensions_allowed,
        );
        context.webrtc_guarded = crate::webview::args::webrtc_is_guarded(&config);
        self.contexts.insert(name.to_string(), context);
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

    /// Remembers a favicon loaded from the database at startup. Unlike
    /// [`Core::remember_favicon`], it never overwrites one a page has
    /// already reported this run (more current than what was stored
    /// before), and it is not persisted again - it came from there.
    pub fn remember_loaded_favicon(&mut self, host: String, data_url: String) {
        remember_in_favicon_cache_if_absent(
            &mut self.favicons,
            &mut self.favicon_order,
            FAVICON_CACHE_LIMIT,
            host,
            data_url,
        );
    }

    /// Remembers a favicon for `host`. Returns `(changed, bar_changed)`:
    /// `changed` is true when the icon is new or different from what was
    /// cached, and `bar_changed` is true when a bookmark on the bookmarks bar
    /// matches `host` (so toolbars need a fresh snapshot).
    pub fn remember_favicon(&mut self, host: &str, data_url: &str, persist: bool) -> (bool, bool) {
        if host.is_empty() || data_url.len() > 200_000 {
            return (false, false);
        }
        let changed = remember_in_favicon_cache(
            &mut self.favicons,
            &mut self.favicon_order,
            FAVICON_CACHE_LIMIT,
            host,
            data_url,
        );
        // A site on the bookmarks bar has a new icon: the bar is sent again,
        // by every window that shows it (see `BrowserWindow::flush`).
        let bar_changed = changed
            && self
                .bookmarks_bar
                .iter()
                .any(|item| crate::history::favicon_hosts_match(&item.host, host));
        if bar_changed {
            self.bookmarks_rev += 1;
        }
        if persist && changed {
            let (host, data) = (host.to_string(), self.favicons[host].clone());
            self.db.execute("store favicon", move |conn| {
                conn.execute(
                    "INSERT INTO favicons (host, data, updated_at) VALUES (?1, ?2, ?3)
                     ON CONFLICT(host) DO UPDATE SET data = excluded.data, updated_at = excluded.updated_at",
                    rusqlite::params![host, data.as_ref(), crate::storage::now_ms()],
                )?;
                Ok(())
            });
        }
        (changed, bar_changed)
    }

    /// Drops every favicon except those `keep` approves of.
    pub fn forget_favicons_except(&mut self, keep: impl Fn(&str) -> bool) {
        self.favicons.retain(|host, _| keep(host));
        let favicons = &self.favicons;
        self.favicon_order
            .retain(|host| favicons.contains_key(host));
    }

    pub fn favicon_for_host(&self, host: &str) -> Option<&Arc<str>> {
        if host.is_empty() {
            return None;
        }
        self.favicons.get(host).or_else(|| {
            crate::history::favicon_host_alternate(host).and_then(|alt| self.favicons.get(&alt))
        })
    }

    pub fn favicon_for_url(&self, url: &str) -> Option<&Arc<str>> {
        self.favicon_for_host(&crate::navigation::host_of(url))
    }

    /// The icons of the sites on the bookmarks bar, by host.
    pub fn bookmark_icons(&self) -> Value {
        let mut icons = serde_json::Map::new();
        for item in &self.bookmarks_bar {
            if !icons.contains_key(&item.host) {
                if let Some(icon) = self.favicon_for_host(&item.host) {
                    icons.insert(item.host.clone(), Value::String(icon.to_string()));
                }
            }
        }
        Value::Object(icons)
    }

    /// Startup and import self-tests check that no unsolicited probe was queued.
    pub(super) fn favicon_probe_count(&self) -> usize {
        self.favicon_probed.len()
    }

    /// Probes `/favicon.ico` in the background for bookmarked / New Tab web
    /// URLs that have no cached icon yet, strictly through the default proxy
    /// context (honoring site rules and kill switch) and at most once per host
    /// per session.
    pub fn prefetch_missing_favicons(&mut self, urls: impl IntoIterator<Item = String>) {
        const MAX_BATCH: usize = 12;
        const MAX_PROBED: usize = 256;

        // The user may have opted out while the bookmark query was pending.
        if !self.settings.prefetch_site_icons {
            return;
        }
        let mut queued = 0usize;
        for raw_url in urls {
            if queued >= MAX_BATCH || self.favicon_probed.len() >= MAX_PROBED {
                break;
            }
            let host = crate::navigation::host_of(&raw_url);
            if host.is_empty()
                || self.favicon_for_host(&host).is_some()
                || self.favicon_probed.contains(&host)
            {
                continue;
            }
            let Some(ico_str) = crate::webview::icons::site_favicon_url(&raw_url) else {
                continue;
            };
            let Ok(ico_url) = url::Url::parse(&ico_str) else {
                continue;
            };
            self.favicon_probed.insert(host.clone());
            queued += 1;
            let events = self.events.clone();
            self.proxy.download_in(
                DEFAULT_CONTEXT,
                ico_url,
                "Velocity-Browser",
                crate::webview::icons::MAX_ICON_BYTES,
                std::time::Duration::from_secs(5),
                move |answer| {
                    let Some(data_url) = answer
                        .ok()
                        .and_then(|bytes| crate::webview::icons::icon_data_url_from_bytes(&bytes))
                    else {
                        return;
                    };
                    let _ = events.send_event(UserEvent::Task(Box::new(
                        move |app: &mut super::App| {
                            // A tab or the startup cache may already have supplied
                            // a better icon while this speculative download ran.
                            if !app.core.settings.prefetch_site_icons
                                || app.core.favicon_for_host(&host).is_some()
                                || !app.windows.values().any(|win| !win.private)
                            {
                                return;
                            }
                            let (changed, bar_changed) =
                                app.core.remember_favicon(&host, &data_url, true);
                            if changed {
                                let payload = serde_json::json!({ "host": host, "data": data_url });
                                for win in app.windows.values_mut() {
                                    if bar_changed {
                                        win.mark_dirty();
                                    }
                                    win.broadcast_page_event("favicons.changed", &payload);
                                }
                            }
                        },
                    )));
                },
            );
        }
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
    translate_target_for(settings, ui_language, &system_language())
}

fn translate_target_for(
    settings: &crate::settings::Settings,
    ui_language: &str,
    system_language: &str,
) -> String {
    if !settings.translate_target.is_empty() {
        return settings.translate_target.clone();
    }
    crate::translate::primary_language(system_language).unwrap_or_else(|| ui_language.to_string())
}

/// Resolves the "auto" language setting from the system locale.
pub fn resolve_language(setting: &str) -> String {
    resolve_language_for(setting, &system_language())
}

fn resolve_language_for(setting: &str, system_language: &str) -> String {
    match setting {
        "ru" => "ru".into(),
        "uk" => "uk".into(),
        "en" => "en".into(),
        _ => {
            let system = system_language.to_ascii_lowercase();
            if system.starts_with("ru") {
                "ru".into()
            } else if system.starts_with("uk") {
                "uk".into()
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

fn motion_query(tabs: bool, popups: bool, pages: bool) -> &'static str {
    match (tabs, popups, pages) {
        (true, true, true) => "tpg",
        (true, true, false) => "tp",
        (true, false, true) => "tg",
        (true, false, false) => "t",
        (false, true, true) => "pg",
        (false, true, false) => "p",
        (false, false, true) => "g",
        (false, false, false) => "-",
    }
}

/// The customized look as query parameters (see `CoreState::look`).
fn look_query(s: &crate::settings::Settings) -> String {
    use crate::settings::{CornerStyle, NewTabBackground, TabCloseButtons, UiFontSize};
    format!(
        "font={}&corners={}&tint={}&tabclose={}&scroll={}&menuicons={}&ntbg={}&clock={}",
        match s.ui_font_size {
            UiFontSize::Small => "small",
            UiFontSize::Medium => "medium",
            UiFontSize::Large => "large",
        },
        match s.corner_style {
            CornerStyle::Square => "square",
            CornerStyle::Rounded => "rounded",
            CornerStyle::Round => "round",
        },
        u8::from(s.tinted_chrome),
        match s.tab_close_buttons {
            TabCloseButtons::Hover => "hover",
            TabCloseButtons::Always => "always",
        },
        if s.thin_scrollbars { "thin" } else { "wide" },
        u8::from(s.menu_icons),
        match s.newtab_background {
            NewTabBackground::Plain => "plain",
            NewTabBackground::Glow => "glow",
            NewTabBackground::Aurora => "aurora",
        },
        u8::from(s.newtab_clock),
    )
}

#[cfg(test)]
mod tests {
    #[test]
    fn motion_query_matches_all_eight_combinations() {
        assert_eq!(super::motion_query(true, true, true), "tpg");
        assert_eq!(super::motion_query(true, true, false), "tp");
        assert_eq!(super::motion_query(true, false, true), "tg");
        assert_eq!(super::motion_query(true, false, false), "t");
        assert_eq!(super::motion_query(false, true, true), "pg");
        assert_eq!(super::motion_query(false, true, false), "p");
        assert_eq!(super::motion_query(false, false, true), "g");
        assert_eq!(super::motion_query(false, false, false), "-");
    }

    #[test]
    fn look_query_carries_every_customization() {
        let mut settings = crate::settings::Settings::default();
        assert_eq!(
            super::look_query(&settings),
            "font=medium&corners=rounded&tint=0&tabclose=hover&scroll=thin&menuicons=1&ntbg=glow&clock=1"
        );
        settings.ui_font_size = crate::settings::UiFontSize::Large;
        settings.corner_style = crate::settings::CornerStyle::Square;
        settings.tinted_chrome = true;
        settings.tab_close_buttons = crate::settings::TabCloseButtons::Always;
        settings.thin_scrollbars = false;
        settings.menu_icons = false;
        settings.newtab_background = crate::settings::NewTabBackground::Aurora;
        settings.newtab_clock = false;
        assert_eq!(
            super::look_query(&settings),
            "font=large&corners=square&tint=1&tabclose=always&scroll=wide&menuicons=0&ntbg=aurora&clock=0"
        );
    }

    use super::*;

    #[test]
    fn extension_click_keeps_the_original_route_and_hides_internal_urls() {
        let mut tab = crate::tabs::Tab::new(1, "https://example.org/");
        tab.context = "proxy:7".into();
        let click = ExtensionClick::from_tab("test".into(), &tab);
        tab.context = crate::tabs::DEFAULT_CONTEXT.into();
        tab.url = "velocity://settings".into();
        assert_eq!(click.context, "proxy:7");
        assert_eq!(click.tab["url"], "https://example.org/");
        let internal = ExtensionClick::from_tab("test".into(), &tab);
        assert_eq!(internal.tab, json!({ "active": true }));
    }

    #[test]
    fn resolve_language_prefers_an_explicit_setting_over_the_system_locale() {
        assert_eq!(resolve_language_for("ru", "en-US"), "ru");
        assert_eq!(resolve_language_for("en", "ru-RU"), "en");
        assert_eq!(resolve_language_for("uk", "en-US"), "uk");
    }

    #[test]
    fn resolve_language_falls_back_to_the_system_locale() {
        assert_eq!(resolve_language_for("auto", "ru-RU"), "ru");
        assert_eq!(resolve_language_for("auto", "RU"), "ru");
        assert_eq!(resolve_language_for("auto", "ru_RU.UTF-8"), "ru");
        assert_eq!(resolve_language_for("auto", "uk-UA"), "uk");
        assert_eq!(resolve_language_for("auto", "en-US"), "en");
        // Anything that is not one of the interface languages falls through
        // the same way an unset or unrecognized locale does: to "en".
        assert_eq!(resolve_language_for("", ""), "en");
        assert_eq!(resolve_language_for("fr", "fr-FR"), "en");
    }

    #[test]
    fn translate_target_prefers_an_explicit_setting() {
        let settings = crate::settings::Settings {
            translate_target: "de".into(),
            ..crate::settings::Settings::default()
        };
        assert_eq!(translate_target_for(&settings, "en", "ru-RU"), "de");
    }

    #[test]
    fn translate_target_falls_back_to_the_system_locale_then_the_interface_language() {
        let settings = crate::settings::Settings::default();
        assert_eq!(translate_target_for(&settings, "en", "ru-RU"), "ru");
        // A locale translate::primary_language reads nothing out of: the
        // interface language, instead.
        assert_eq!(translate_target_for(&settings, "en", ""), "en");
    }

    #[test]
    fn favicon_cache_evicts_the_oldest_entry_once_full_not_an_arbitrary_one() {
        let mut favicons = HashMap::new();
        let mut order = VecDeque::new();
        for (host, icon) in [("a", "1"), ("b", "2"), ("c", "3")] {
            remember_in_favicon_cache(&mut favicons, &mut order, 3, host, icon);
        }
        assert_eq!(favicons.len(), 3);
        // Full: remembering a fourth host evicts "a", the oldest, not
        // whichever one a HashMap happens to iterate first.
        remember_in_favicon_cache(&mut favicons, &mut order, 3, "d", "4");
        assert_eq!(favicons.len(), 3);
        assert!(!favicons.contains_key("a"), "the oldest entry survived");
        for host in ["b", "c", "d"] {
            assert!(favicons.contains_key(host), "{host} was evicted instead");
        }
    }

    #[test]
    fn favicon_cache_touching_an_entry_again_keeps_it_from_being_the_next_eviction() {
        let mut favicons = HashMap::new();
        let mut order = VecDeque::new();
        for (host, icon) in [("a", "1"), ("b", "2"), ("c", "3")] {
            remember_in_favicon_cache(&mut favicons, &mut order, 3, host, icon);
        }
        // "a" is remembered again: it is now the freshest, not the oldest.
        remember_in_favicon_cache(&mut favicons, &mut order, 3, "a", "1-new");
        remember_in_favicon_cache(&mut favicons, &mut order, 3, "d", "4");
        assert!(
            favicons.contains_key("a"),
            "a recently-touched entry was evicted"
        );
        assert!(!favicons.contains_key("b"), "b, now the oldest, survived");
    }

    #[test]
    fn favicon_cache_if_absent_never_overwrites_an_existing_entry() {
        let mut favicons = HashMap::new();
        let mut order = VecDeque::new();
        remember_in_favicon_cache(&mut favicons, &mut order, 3, "a", "fresh");
        remember_in_favicon_cache_if_absent(
            &mut favicons,
            &mut order,
            3,
            "a".into(),
            "stale from storage".into(),
        );
        assert_eq!(favicons.get("a").map(AsRef::as_ref), Some("fresh"));
        remember_in_favicon_cache_if_absent(&mut favicons, &mut order, 3, "b".into(), "2".into());
        assert_eq!(favicons.get("b").map(AsRef::as_ref), Some("2"));
        assert_eq!(favicons.len(), 2);
    }

    #[test]
    fn favicon_cache_identical_update_reports_unchanged_and_refreshes_recency() {
        let mut favicons = HashMap::new();
        let mut order = VecDeque::new();
        assert!(remember_in_favicon_cache(
            &mut favicons,
            &mut order,
            3,
            "a",
            "1"
        ));
        assert!(remember_in_favicon_cache(
            &mut favicons,
            &mut order,
            3,
            "b",
            "2"
        ));
        assert!(remember_in_favicon_cache(
            &mut favicons,
            &mut order,
            3,
            "c",
            "3"
        ));
        assert!(!remember_in_favicon_cache(
            &mut favicons,
            &mut order,
            3,
            "a",
            "1"
        ));
        assert!(remember_in_favicon_cache(
            &mut favicons,
            &mut order,
            3,
            "d",
            "4"
        ));
        assert!(favicons.contains_key("a"));
        assert!(!favicons.contains_key("b"));
        assert_eq!(favicons.len(), order.len());

        let mut empty = HashMap::new();
        let mut empty_order = VecDeque::new();
        assert!(!remember_in_favicon_cache(
            &mut empty,
            &mut empty_order,
            0,
            "a",
            "1"
        ));
        remember_in_favicon_cache_if_absent(
            &mut empty,
            &mut empty_order,
            0,
            "a".into(),
            "1".into(),
        );
        assert!(empty.is_empty() && empty_order.is_empty());
    }

    #[test]
    fn favicon_cache_at_full_limit_reuses_and_evicts_lru_without_drift() {
        let mut favicons = HashMap::new();
        let mut order = VecDeque::new();
        for i in 0..FAVICON_CACHE_LIMIT {
            assert!(remember_in_favicon_cache(
                &mut favicons,
                &mut order,
                FAVICON_CACHE_LIMIT,
                &format!("h{i}.example"),
                "data:icon",
            ));
        }
        // Touch h0 (changed) and h1 (identical): both move to back without growing cache.
        assert!(remember_in_favicon_cache(
            &mut favicons,
            &mut order,
            FAVICON_CACHE_LIMIT,
            "h0.example",
            "data:icon-updated",
        ));
        assert!(!remember_in_favicon_cache(
            &mut favicons,
            &mut order,
            FAVICON_CACHE_LIMIT,
            "h1.example",
            "data:icon",
        ));
        // Insert 100 new hosts: h2..h101 are evicted; h0 and h1 remain.
        for i in 0..100 {
            remember_in_favicon_cache(
                &mut favicons,
                &mut order,
                FAVICON_CACHE_LIMIT,
                &format!("new{i}.example"),
                "data:new",
            );
        }
        assert_eq!(favicons.len(), FAVICON_CACHE_LIMIT);
        assert_eq!(order.len(), FAVICON_CACHE_LIMIT);
        assert_eq!(
            favicons.get("h0.example").map(AsRef::as_ref),
            Some("data:icon-updated")
        );
        assert!(favicons.contains_key("h1.example"));
        assert!(!favicons.contains_key("h2.example"));
        assert!(!favicons.contains_key("h101.example"));
        assert!(favicons.contains_key("h102.example"));
        let unique: HashSet<&String> = order.iter().collect();
        assert_eq!(unique.len(), order.len());
    }
}

#[cfg(test)]
#[test]
fn two_hundred_tabs_share_ten_cached_images() {
    let mut icons = HashMap::new();
    let mut order = std::collections::VecDeque::new();
    let tabs: Vec<_> = (0..200)
        .map(|id| {
            let host = format!("h{}.example", id % 10);
            let data = format!("{:032768}", id % 10);
            remember_in_favicon_cache(&mut icons, &mut order, 10, &host, &data);
            let mut tab = crate::tabs::Tab::new(id, format!("https://{host}/"));
            tab.favicon = Some(icons[&host].clone());
            tab
        })
        .collect();
    assert_eq!(icons.values().map(|icon| icon.len()).sum::<usize>(), 327680);
    for tab in tabs {
        let host = crate::navigation::host_of(&tab.url);
        assert!(Arc::ptr_eq(tab.favicon.as_ref().unwrap(), &icons[&host]));
    }
    // Identical refresh keeps the exact Arc allocation; changed data replaces it.
    let before = icons["h0.example"].clone();
    assert!(!remember_in_favicon_cache(
        &mut icons,
        &mut order,
        10,
        "h0.example",
        &before,
    ));
    assert!(Arc::ptr_eq(&icons["h0.example"], &before));
    assert!(remember_in_favicon_cache(
        &mut icons,
        &mut order,
        10,
        "h0.example",
        "data:updated",
    ));
    assert!(!Arc::ptr_eq(&icons["h0.example"], &before));
    assert_eq!(icons["h0.example"].as_ref(), "data:updated");
}

#[cfg(test)]
#[test]
fn favicon_cache_zero_limit_and_language_resolution_edge_cases() {
    let mut icons = HashMap::new();
    let mut order = VecDeque::new();
    assert!(!remember_in_favicon_cache(
        &mut icons,
        &mut order,
        0,
        "a.example",
        "data:a"
    ));
    remember_in_favicon_cache_if_absent(
        &mut icons,
        &mut order,
        0,
        "a.example".into(),
        "data:a".into(),
    );
    assert!(icons.is_empty());
    assert!(order.is_empty());

    assert_eq!(resolve_language_for("auto", "ru-RU"), "ru");
    assert_eq!(resolve_language_for("auto", "uk-UA"), "uk");
    assert_eq!(resolve_language_for("auto", "fr-FR"), "en");
    assert_eq!(resolve_language_for("auto", ""), "en");
    assert_eq!(resolve_language_for("uk", "en-US"), "uk");

    let mut settings = crate::settings::Settings::default();
    assert_eq!(translate_target_for(&settings, "en", "uk-UA"), "uk");
    assert_eq!(translate_target_for(&settings, "ru", ""), "ru");
    settings.translate_target = "de".into();
    assert_eq!(translate_target_for(&settings, "en", "ru-RU"), "de");
}
