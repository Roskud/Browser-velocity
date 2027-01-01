//! One browser window: the tao window, its toolbar and popup WebViews, its
//! tab strip and the content WebViews attached to tabs.
//!
//! The window owns the model ([`TabStrip`]) and keeps the WebViews and the
//! toolbar document in sync with it. Anything that concerns other windows or
//! the whole application is queued on [`Core::actions`].

use std::{collections::HashMap, time::Instant};

use serde_json::{json, Value};
use tao::{
    dpi::{LogicalSize, PhysicalPosition, PhysicalSize},
    event_loop::EventLoopWindowTarget,
    window::{Window, WindowBuilder, WindowId},
};

use super::layout::{
    popup_rect, popup_room, PopupAlign, Rect, WindowLayout, BOOKMARKS_BAR_HEIGHT,
    CHROME_BASE_HEIGHT,
};
use crate::{
    app::shell::{
        state::{AppAction, Responder},
        Core, UserEvent,
    },
    navigation::{self, internal, resolve_input, BlockReason, NavTarget, ResolveOptions},
    storage::now_ms,
    tabs::{
        lifecycle,
        session::{SessionWindow, WindowPlacement},
        InputCheck, InsertAt, Tab, TabId, TabState, TabStrip, DEFAULT_CONTEXT,
    },
    ui::{ipc::event_script, toolbar_tabs::ToolbarTabs},
    webview::{
        events::ViewId,
        host::{
            create_content_view, create_ui_view, ContentSpec, ContentView, ExtensionPopupView,
            Parent, UiSpec, UiView,
        },
    },
};

pub(crate) mod extension_popup;
mod find;
mod passwords;
pub(crate) mod peek;
pub mod recovery;
#[cfg(windows)]
mod status_bubble;
mod tab_move;
mod transfer;

/// The least time between two states sent to the toolbar.
const STATE_GAP: std::time::Duration = std::time::Duration::from_millis(33);
/// The popup that shows what a tab under the pointer is: it never takes a
/// menu's place nor the keyboard (see `open_overlay`).
const TAB_CARD: &str = "tab_card";

/// Popups that only show, and never take the keyboard: a tab's card and a
/// selection's bar. They never take the place of a popup the user opened.
fn keeps_keyboard_away(kind: &str) -> bool {
    kind == TAB_CARD || kind == crate::browser::page_tools::SELECTION_POPUP
}

/// The toolbar's height as the window follows it: the latest height its
/// document reported, and the number of the state snapshot it was measured
/// with.
#[derive(Clone, Copy, Debug, PartialEq)]
struct ChromeHeight {
    height: f64,
    rev: u64,
}

impl ChromeHeight {
    /// Takes a report of `height`, measured with snapshot `rev` rendered,
    /// when `sent` is the number of the last snapshot sent. Returns whether
    /// the height changed, so that the page is to move.
    fn take_report(&mut self, height: f64, rev: u64, sent: u64) -> bool {
        if !height.is_finite() {
            return false;
        }
        // A document cannot have rendered a snapshot that was never sent.
        let rev = rev.min(sent);
        // Measured before a snapshot whose height is already followed: it
        // says how the toolbar looked earlier. Any other report counts, also
        // one measured before the latest snapshot - the document reports
        // only when its height changes, so a report for the latest one may
        // never come.
        if rev < self.rev {
            return false;
        }
        self.rev = rev;
        let height = height.clamp(0.0, super::layout::CHROME_MAX_HEIGHT);
        if (height - self.height).abs() <= 0.5 {
            return false;
        }
        self.height = height;
        true
    }
}

/// Does the toolbar need a new state? When something it shows changed
/// (`dirty`), and when the bookmarks bar it shows is older than the bar
/// there is now - a site on it has a new icon, or the bar was read again: a
/// state carries the bar only when it changed, and nothing else may come
/// along to bring it.
fn toolbar_wants_state(dirty: bool, bar_shown: bool, bar_sent: Option<u64>, bar_now: u64) -> bool {
    dirty || (bar_shown && bar_sent != Some(bar_now))
}

/// What to open in a new window.
pub enum InitialTabs<'a> {
    /// One new tab page.
    NewTab,
    /// These addresses (anything the address bar accepts).
    Urls(Vec<String>),
    /// A saved window; tabs other than the active one stay unloaded.
    Restore(&'a SessionWindow),
    /// Stay hidden until the native tab transfer succeeds.
    AwaitingMove,
}

pub struct WindowOptions<'a> {
    pub private: bool,
    pub placement: Option<WindowPlacement>,
    pub tabs: InitialTabs<'a>,
}

/// What the page context menu on screen can do besides the engine's own
/// commands.
pub struct PageMenuState {
    pub request: u64,
    pub tab: TabId,
    pub actions: Vec<super::context_menu::ContextAction>,
    /// The rows on screen.
    pub rows: Vec<super::context_menu::MenuRow>,
    /// When the menu was put on screen.
    pub opened: Instant,
}

/// How a URL opened from the UI is placed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Disposition {
    /// Navigate the current tab.
    #[default]
    Current,
    /// New tab, switch to it.
    Foreground,
    /// New tab, stay on the current one.
    Background,
    /// A new window of the same kind (private from a private window). From
    /// a tab bound to a proxy, a new tab in that tab's context instead: a
    /// new window would start on the default route.
    NewWindow,
}

/// Per-tab navigation bookkeeping that is not part of the tab model.
#[derive(Default)]
pub struct NavMeta {
    /// When the current navigation started.
    pub started: Option<Instant>,
    /// The navigation came from the address bar.
    pub typed: bool,
    /// `https://` was assumed for a schemeless address, or tried first for
    /// an `http://` one; on a connection failure the browser may retry once
    /// over HTTP.
    pub https_upgraded: bool,
    /// The user asked for `http://` itself, and `https://` is tried first:
    /// a rejected certificate sends the browser on over HTTP as well.
    pub http_asked: bool,
    pub bookmarked: bool,
    /// Host for which the user continued past a certificate warning.
    pub cert_error_host: Option<String>,
    /// Display URL the current navigation is heading to.
    pub pending_url: Option<String>,
    /// The navigation in flight turned into a download: it will be reported
    /// as aborted, which is not an error and must not replace the page.
    pub became_download: bool,
    /// A navigation was reported as aborted and it is not yet known whether
    /// a download is the reason: `(platform URL, error status)`.
    pub aborted: Option<(String, i32)>,
    /// When an external protocol launch was last handled on this tab, so
    /// WebView2's subsequent `CONNECTION_ABORTED` on the hand-off is not
    /// turned into a "Connection lost" error page.
    pub external_uri_at: Option<Instant>,
    /// A navigation of this tab to an external application protocol is in
    /// flight: its scheme, and whether the system reported an application
    /// for it. It ends with the navigation's result, which never brings a
    /// document of its own.
    pub external_nav: Option<(String, bool)>,
    /// The error page was asked to take the place of the document in this
    /// tab and has not begun to load yet. It gets there through the
    /// document itself (so that it replaces the failed entry of the
    /// history), which happens a moment later.
    pub error_page_due: bool,
    /// A navigation started while the error page was still due: `(display
    /// URL, typed, https upgraded)`. When the page arrives after all, the
    /// engine drops this navigation for it, and the navigation policy
    /// refuses the page, which nobody is waiting for any more. The
    /// navigation is then started again.
    pub restart_after_error_page: Option<(String, bool, bool)>,
    /// The document now in this tab has had its own text replaced by a
    /// translation of it (`translate::apply_script`) - cleared, with
    /// nothing more to do, the moment a new document starts loading.
    pub translated: bool,
    /// The language the translation was made from (`None`: found by the
    /// translator), for what follows it.
    pub translated_from: Option<String>,
    /// Counts translations begun, and given up, in this tab: an answer for
    /// an older one is not put in (see `TranslateJob`).
    pub translate_generation: u64,
    /// A translation, or what follows one, is being asked for.
    pub translate_busy: bool,
    /// Counts the documents loaded in this tab: what was offered to one is
    /// not done to the next.
    pub document: u64,
}

pub use super::infobars::{Infobar, InfobarAction, Infobars};

/// Popups a tab asked for and did not get.
#[derive(Default, Clone, Debug)]
struct BlockedPopups {
    /// How many, since the page was loaded.
    count: u32,
    /// The address of the latest (already checked to be a web address).
    url: String,
}

#[derive(Default, Clone, Debug)]
pub struct FindState {
    pub open: bool,
    pub text: String,
    pub matches: u32,
    pub active: u32,
    /// Whether `matches` / `active` are real numbers (the engine reported
    /// them) or unknown.
    pub counted: bool,
}

struct OverlayOpen {
    search: Option<std::sync::Arc<crate::history::TabSearchIndex>>,
    kind: String,
    anchor: Rect,
    align: PopupAlign,
    generation: u64,
    data: Value,
    shown: bool,
    /// Pending permission / context-menu request answered through the popup.
    request: Option<u64>,
}

pub struct BrowserWindow {
    pub window: Window,
    #[cfg(not(windows))]
    fixed: gtk::Fixed,
    /// The status line (the link under the pointer), made when first shown.
    #[cfg(windows)]
    status: Option<status_bubble::StatusBubble>,
    pub private: bool,
    chrome: UiView,
    chrome_token: Option<String>,
    overlay: Option<UiView>,
    overlay_token: Option<String>,
    overlay_open: Option<OverlayOpen>,
    /// The last popup closed: its kind, whether it had been shown, and why.
    last_overlay_close: Option<(String, bool, &'static str)>,
    overlay_generation: u64,
    /// The link preview open over a tab (see `peek`).
    peek: Option<peek::Peek>,
    /// When the last link preview opened.
    peek_opened: Option<Instant>,
    /// When the bar of a selection last opened.
    selection_opened: Option<Instant>,
    /// An extension's window that is open (see `extension_popup`).
    extension_popup: Option<extension_popup::ExtensionPopup>,
    /// Why the last extension's window closed.
    extension_popup_last_close: Option<&'static str>,
    /// The extension whose window closed last because something else was
    /// clicked, and when: a click on its own button right after does not
    /// open it again.
    extension_popup_closed: Option<(String, Instant)>,
    /// Closed extension windows whose own pages started downloads (an
    /// "Export", say) - kept only until those finish, exactly like closed
    /// tabs' views (see `detached`). Keyed by `ViewId` so a second closing
    /// popup does not overwrite and abort an earlier popup's download.
    pub(super) detached_extension_popups: HashMap<ViewId, ExtensionPopupView>,
    /// The browser's own actions offered by the page menu that is open, and
    /// the request and tab they belong to.
    pub(super) page_menu: Option<PageMenuState>,
    pub strip: TabStrip,
    pub(crate) views: HashMap<TabId, ContentView>,
    pub(super) view_tabs: HashMap<ViewId, TabId>,
    /// Counts applications of the window layout: a view whose bounds were
    /// set for the current number does not need them set again.
    layout_epoch: u64,
    /// Tabs whose views are still shown underneath the active one and are
    /// hidden a moment after a switch (see `activate_tab`).
    hide_later: Vec<TabId>,
    /// The active tab's view was shown and is still to be given the
    /// keyboard focus. Moving the focus is a slow call into the engine
    /// (about 20 ms measured), so it follows the switch instead of being
    /// part of it - unless something else asked for the focus meanwhile.
    focus_later: std::cell::Cell<bool>,
    /// A WebView created ahead of need, holding nothing but the engine's
    /// initial empty document. The next tab that needs a view in the default
    /// context takes it instead of waiting for a new one to be created.
    pub(crate) spare: Option<ContentView>,
    /// Closed tabs whose WebView is kept until its downloads finish.
    detached: HashMap<ViewId, ContentView>,
    /// Popups that were not opened because no user gesture was behind them,
    /// per tab that asked.
    blocked_popups: HashMap<TabId, BlockedPopups>,
    /// When the page of a tab last had tabs opened for it.
    popup_times: HashMap<TabId, Vec<Instant>>,
    /// Where the toolbar last said each tab's middle is (logical pixels
    /// from the window's left), in the strip's order: where a tab dropped
    /// onto this window goes.
    pub(crate) tab_middles: Vec<(TabId, f64)>,
    /// Where a tab dragged from another window would go, shown on the strip.
    pub(crate) drop_hint: Option<usize>,
    /// A number of its own for the run, by which a page names it (the
    /// tab menu's "Move to window").
    pub serial: u64,
    /// An export of proxies with their passwords the user has yet to confirm.
    proxy_export: Option<crate::proxy::commands::PendingExport>,
    /// Bridge tokens of internal pages, per tab.
    page_tokens: HashMap<TabId, String>,
    /// An extension a page of a store asked for, and the store, for the
    /// page of extensions to offer for installing (`extensions.take_offer`).
    pub store_offer: Option<crate::extensions::webstore::Reference>,
    /// Sites whose offer of a translation the user turned down in this
    /// window: it is not made again until the window closes.
    pub translate_declined: std::collections::HashSet<String>,
    /// Sign-ins the user may want saved, per tab (`passwords`).
    pending_logins: HashMap<TabId, passwords::PendingLogin>,
    /// Saved accounts offered to the page of a tab.
    fill_offers: HashMap<TabId, passwords::FillOffer>,
    /// A strong password offered to the page of a tab: its site and the
    /// document it was offered to.
    new_password_offers: HashMap<TabId, (String, u64)>,
    /// Sites whose saved accounts the user asked not to be offered in this
    /// window.
    password_fill_declined: std::collections::HashSet<String>,
    pub nav: HashMap<TabId, NavMeta>,
    chrome_height: ChromeHeight,
    /// Number of the last state snapshot sent to the toolbar.
    chrome_rev: u64,
    chrome_tabs: ToolbarTabs,
    /// The theme the toolbar document last said it shows, and its language.
    chrome_theme: String,
    chrome_language: String,
    /// How many bookmarks the toolbar document last said its bar shows.
    chrome_bookmarks: u32,
    /// The version of the bookmarks bar the toolbar was last sent.
    chrome_bookmarks_rev: Option<u64>,
    chrome_pins: crate::extensions::toolbar::ToolbarPins,
    /// When the toolbar was last sent its state.
    last_flush: Option<Instant>,
    pub fullscreen: bool,
    pub page_fullscreen: bool,
    pub find: FindState,
    recent_find: find::Recent,
    pub(crate) shortcut_snapshot: crate::browser::newtab::Snapshot,
    pub(crate) settings_index: Option<(TabId, u64, crate::settings::search::Index)>,
    pub infobars: Infobars,
    /// The toolbar needs a fresh state snapshot.
    dirty: bool,
    /// Tabs changed in a way the session file should record.
    pub session_dirty: bool,
    /// Download rows and file names by (view, engine key). The name is
    /// kept for the notice of a download that fails.
    pub downloads: HashMap<(ViewId, u64), (i64, String)>,
    transfer_rates: transfer::Transfers,
    /// Downloads waiting for the "Save as" dialog, one dialog at a time:
    /// (view, request, suggested path).
    pub(crate) save_queue: std::collections::VecDeque<(ViewId, u64, std::path::PathBuf)>,
    /// A "Save as" dialog of the window is open.
    pub(crate) save_dialog_open: bool,
    pub closing: bool,
    /// Whether the window was minimized when its size last changed (see
    /// `recovery::follow_minimized`).
    minimized: bool,
    /// Hiding to the tray does not generate a Windows minimize event.
    in_tray: bool,
}

/// Role of a WebView inside a window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViewRole {
    Chrome,
    Overlay,
    Tab(TabId),
    /// A closed tab kept alive for its downloads.
    Detached,
    /// An extension's window (see `extension_popup`).
    ExtensionPopup,
    /// The page of a link preview (see `peek`).
    Peek,
}

impl BrowserWindow {
    pub fn id(&self) -> WindowId {
        self.window.id()
    }

    fn parent(&self) -> Parent<'_> {
        Parent {
            window: &self.window,
            #[cfg(not(windows))]
            fixed: &self.fixed,
        }
    }

    /// Creates a window with its toolbar and initial tabs.
    pub fn open(
        core: &mut Core,
        target: &EventLoopWindowTarget<UserEvent>,
        options: WindowOptions<'_>,
    ) -> Result<BrowserWindow, String> {
        let native_frame = core.native_frame();
        let appearance = core.appearance();
        let mut builder = WindowBuilder::new()
            .with_title(crate::PRODUCT_NAME)
            .with_min_inner_size(LogicalSize::new(
                super::layout::MIN_WINDOW_WIDTH,
                super::layout::MIN_WINDOW_HEIGHT,
            ))
            .with_decorations(native_frame)
            .with_background_color(appearance.background())
            .with_visible(false);
        match options.placement.filter(WindowPlacement::is_sane) {
            Some(placement) => {
                builder = builder
                    .with_inner_size(PhysicalSize::new(placement.width, placement.height))
                    .with_position(PhysicalPosition::new(placement.x, placement.y))
                    .with_maximized(placement.maximized);
            }
            None => {
                builder = builder.with_inner_size(LogicalSize::new(1280.0, 820.0));
            }
        }
        #[cfg(windows)]
        {
            use tao::platform::windows::{IconExtWindows, WindowBuilderExtWindows};
            builder = builder
                .with_undecorated_shadow(!native_frame)
                .with_theme(frame_theme(appearance.theme));
            // Icon resource 1 is embedded by build.rs.
            if let Ok(icon) = tao::window::Icon::from_resource(1, None) {
                builder = builder.with_window_icon(Some(icon));
            }
        }
        crate::app::shell::watchdog::stage("create_window");
        let window = builder.build(target).map_err(|err| err.to_string())?;

        // A saved position may be on a monitor that is gone.
        if options.placement.is_some() && !position_is_visible(&window) {
            if let Some(monitor) = window
                .primary_monitor()
                .or_else(|| window.current_monitor())
            {
                window.set_outer_position(monitor.position());
            }
        }

        #[cfg(not(windows))]
        let fixed = {
            use gtk::prelude::*;
            use tao::platform::unix::WindowExtUnix;
            let fixed = gtk::Fixed::new();
            let vbox = window.default_vbox().ok_or("window has no content box")?;
            vbox.pack_start(&fixed, true, true, 0);
            fixed.show_all();
            fixed
        };

        // Defer showing the host window until the toolbar WebView exists so
        // the window does not paint before `chrome_view_created` (which also
        // avoids early compositor layout stalls on cold CI runners).
        // `VELOCITY_STARTUP_HIDDEN` keeps it hidden until the first tab exists.
        let show_late = std::env::var_os("VELOCITY_STARTUP_HIDDEN").is_some();
        let awaiting_move = matches!(&options.tabs, InitialTabs::AwaitingMove);

        let chrome_height = CHROME_BASE_HEIGHT
            + if core.settings.show_bookmarks_bar {
                BOOKMARKS_BAR_HEIGHT
            } else {
                0.0
            };
        let size = logical_size(&window);
        let layout = WindowLayout {
            width: size.0,
            height: size.1,
            chrome_height,
            fullscreen: false,
        };

        let started = Instant::now();
        crate::app::shell::watchdog::stage("create_toolbar_view");
        let chrome = {
            let parent = Parent {
                window: &window,
                #[cfg(not(windows))]
                fixed: &fixed,
            };
            create_chrome_view(core, &parent, window.id(), options.private, layout.chrome())?
        };
        core.metrics
            .record_webview_creation(started.elapsed().as_secs_f64() * 1000.0);
        core.metrics.mark("chrome_view_created");
        if !show_late && !awaiting_move {
            window.set_visible(true);
            core.metrics.mark("window_visible");
        }
        crate::app::shell::watchdog::stage("create_first_tab");

        let mut this = BrowserWindow {
            window,
            #[cfg(not(windows))]
            fixed,
            #[cfg(windows)]
            status: None,
            private: options.private,
            chrome,
            chrome_token: None,
            overlay: None,
            overlay_token: None,
            overlay_open: None,
            last_overlay_close: None,
            overlay_generation: 0,
            peek: None,
            peek_opened: None,
            selection_opened: None,
            extension_popup: None,
            extension_popup_last_close: None,
            extension_popup_closed: None,
            detached_extension_popups: HashMap::new(),
            page_menu: None,
            strip: TabStrip::new(),
            views: HashMap::new(),
            view_tabs: HashMap::new(),
            layout_epoch: 1,
            hide_later: Vec::new(),
            focus_later: std::cell::Cell::new(false),
            spare: None,
            detached: HashMap::new(),
            blocked_popups: HashMap::new(),
            popup_times: HashMap::new(),
            tab_middles: Vec::new(),
            drop_hint: None,
            serial: {
                static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
                NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            },
            proxy_export: None,
            page_tokens: HashMap::new(),
            store_offer: None,
            translate_declined: Default::default(),
            pending_logins: HashMap::new(),
            fill_offers: HashMap::new(),
            new_password_offers: HashMap::new(),
            password_fill_declined: Default::default(),
            nav: HashMap::new(),
            // A guess until the toolbar reports: it does with its first
            // state.
            chrome_height: ChromeHeight {
                height: chrome_height,
                rev: 0,
            },
            chrome_rev: 0,
            chrome_tabs: ToolbarTabs::default(),
            chrome_theme: String::new(),
            chrome_language: String::new(),
            chrome_bookmarks: 0,
            chrome_bookmarks_rev: None,
            chrome_pins: Default::default(),
            last_flush: None,
            fullscreen: false,
            page_fullscreen: false,
            find: FindState::default(),
            recent_find: Default::default(),
            shortcut_snapshot: Default::default(),
            settings_index: None,
            infobars: Infobars::default(),
            dirty: true,
            session_dirty: false,
            downloads: HashMap::new(),
            transfer_rates: Default::default(),
            save_queue: std::collections::VecDeque::new(),
            save_dialog_open: false,
            closing: false,
            minimized: false,
            in_tray: false,
        };

        match options.tabs {
            InitialTabs::NewTab => {
                this.open_tab(
                    core,
                    "velocity://newtab",
                    InsertAt::End,
                    true,
                    None,
                    DEFAULT_CONTEXT,
                );
            }
            InitialTabs::Urls(urls) => {
                let mut first = true;
                for input in urls {
                    let display = this
                        .resolve_to_display(core, &input)
                        .unwrap_or_else(|| "velocity://newtab".into());
                    this.open_tab(core, &display, InsertAt::End, first, None, DEFAULT_CONTEXT);
                    first = false;
                }
                if this.strip.is_empty() {
                    this.open_tab(
                        core,
                        "velocity://newtab",
                        InsertAt::End,
                        true,
                        None,
                        DEFAULT_CONTEXT,
                    );
                }
            }
            InitialTabs::AwaitingMove => {
                crate::app::shell::watchdog::stage("awaiting_tab_transfer");
                return Ok(this);
            }
            InitialTabs::Restore(saved) => {
                this.strip =
                    crate::tabs::session::restore_window_with_volumes(saved, &core.site_volume);
                this.fill_cached_tab_icons(core);
                match this.strip.active_id() {
                    Some(active) => this.activate_tab(core, active),
                    None => {
                        this.open_tab(
                            core,
                            "velocity://newtab",
                            InsertAt::End,
                            true,
                            None,
                            DEFAULT_CONTEXT,
                        );
                    }
                }
            }
        }
        core.metrics.mark("first_tab_created");
        if show_late {
            this.window.set_visible(true);
            core.metrics.mark("window_visible");
        }
        crate::app::shell::watchdog::stage("window_open");
        Ok(this)
    }

    // ---------------------------------------------------------------- views --

    pub fn role_of(&self, view: ViewId) -> Option<ViewRole> {
        if view == self.chrome.id {
            Some(ViewRole::Chrome)
        } else if self.overlay.as_ref().map(|o| o.id) == Some(view) {
            Some(ViewRole::Overlay)
        } else if let Some(tab) = self.view_tabs.get(&view) {
            Some(ViewRole::Tab(*tab))
        } else if self.detached.contains_key(&view)
            || self.detached_extension_popups.contains_key(&view)
        {
            Some(ViewRole::Detached)
        } else if self.extension_popup_view().map(|popup| popup.id) == Some(view) {
            Some(ViewRole::ExtensionPopup)
        } else if self.peek_view_id() == Some(view) {
            Some(ViewRole::Peek)
        } else {
            None
        }
    }

    pub fn view(&self, tab: TabId) -> Option<&ContentView> {
        self.views.get(&tab)
    }

    pub fn active_view(&self) -> Option<&ContentView> {
        self.strip.active_id().and_then(|id| self.views.get(&id))
    }

    pub fn views(&self) -> impl Iterator<Item = (&TabId, &ContentView)> {
        self.views.iter()
    }

    fn layout_now(&self) -> WindowLayout {
        let size = logical_size(&self.window);
        WindowLayout {
            width: size.0,
            height: size.1,
            chrome_height: self.chrome_height.height,
            fullscreen: self.fullscreen || self.page_fullscreen,
        }
    }

    /// Applies the layout to the toolbar and the active tab.
    pub fn layout(&mut self) {
        let layout = self.layout_now();
        let chrome = layout.chrome();
        // Hidden while the window is minimized (`recovery::follow_minimized`).
        self.chrome
            .set_visible(chrome.height > 0.0 && !self.minimized);
        self.chrome.set_bounds(chrome);
        // Views of other tabs are placed when they are next shown.
        self.layout_epoch += 1;
        let epoch = self.layout_epoch;
        if let Some(view) = self.active_view() {
            view.place(layout.content(), epoch);
        }
        self.place_peek();
    }

    /// Shows the address of the link under the pointer of the tab in front
    /// in the status line (hides it for an empty one).
    pub fn show_status(&mut self, text: &str, dark: bool) {
        #[cfg(windows)]
        {
            use tao::platform::windows::WindowExtWindows;
            if text.is_empty() || self.minimized {
                if let Some(status) = &mut self.status {
                    status.hide();
                }
                return;
            }
            if self.status.is_none() {
                self.status = status_bubble::StatusBubble::new(self.window.hwnd());
            }
            let scale = self.window.scale_factor();
            let content = self.layout_now().content();
            let area = (
                (content.x * scale).round() as i32,
                (content.y * scale).round() as i32,
                (content.width * scale).round() as i32,
                (content.height * scale).round() as i32,
            );
            if let Some(status) = &mut self.status {
                status.show(text, area, dark);
            }
        }
        #[cfg(not(windows))]
        let _ = (text, dark);
    }

    /// The toolbar reported its height (find bar, info bars...), measured
    /// with state snapshot number `rev` rendered (see
    /// [`ChromeHeight::take_report`]).
    pub fn set_chrome_layout(&mut self, height: f64, rev: u64) {
        if self.chrome_height.take_report(height, rev, self.chrome_rev) {
            self.layout();
        }
    }

    /// The theme changed (or, with the "system" theme, the system's look):
    /// the window frame, the color painted behind documents that have not
    /// rendered yet, and the color scheme the engine offers to pages follow.
    /// The UI documents repaint themselves when they are told (`ui.config`).
    pub fn apply_appearance(&mut self, appearance: crate::webview::host::Appearance) {
        #[cfg(windows)]
        self.window.set_theme(frame_theme(appearance.theme));
        self.window
            .set_background_color(Some(appearance.background()));
        self.chrome.set_appearance(appearance);
        if let Some(overlay) = &self.overlay {
            overlay.set_appearance(appearance);
        }
        let views = self
            .views
            .values()
            .chain(self.spare.iter())
            .chain(self.detached.values());
        for view in views {
            view.set_appearance(appearance);
        }
    }

    /// The language of the UI changed. A UI document reads its language
    /// once, when it starts, so each one is loaded again: the toolbar, the
    /// popup document and the browser's own pages in the tabs. (A tab that
    /// shows the error page keeps it as it is until the page is retried.)
    pub fn reload_ui_documents(&mut self, core: &mut Core) {
        self.close_overlay(core, "the language of the UI changed");
        // Nothing is sent to the old documents any more; the new ones
        // introduce themselves when they have loaded.
        self.chrome_token = None;
        self.overlay_token = None;
        let query = core.ui_query(self.private);
        self.chrome
            .load_document(core.flavor, &format!("chrome.html?{query}"));
        if let Some(overlay) = &self.overlay {
            overlay.load_document(core.flavor, &format!("overlay.html?{query}"));
        }
        let pages: Vec<(TabId, String)> = self
            .strip
            .tabs()
            .iter()
            .filter(|tab| tab.error.is_none() && internal::parse_display(&tab.url).is_some())
            .map(|tab| (tab.id, tab.url.clone()))
            .collect();
        for (id, display) in pages {
            if let Some(view) = self.views.get(&id) {
                view.navigate_replacing(&core.to_platform_url(&display, self.private));
            }
        }
        self.dirty = true;
    }

    /// The theme the toolbar document last said it shows ("dark", "light").
    pub fn chrome_theme(&self) -> &str {
        &self.chrome_theme
    }

    /// The language the toolbar document last said it is in ("en", "ru").
    pub fn chrome_language(&self) -> &str {
        &self.chrome_language
    }

    /// The toolbar reported which language it is in.
    pub fn set_chrome_language(&mut self, language: &str) {
        if matches!(language, "en" | "ru") && self.chrome_language != language {
            tracing::debug!(language, "toolbar language reported");
            self.chrome_language = language.to_string();
        }
    }

    /// The toolbar reported which theme it shows.
    pub fn set_chrome_theme(&mut self, theme: &str) {
        if matches!(theme, "dark" | "light") && self.chrome_theme != theme {
            tracing::debug!(theme, "toolbar theme reported");
            self.chrome_theme = theme.to_string();
        }
    }

    /// The toolbar said how many bookmarks its bar shows.
    pub fn set_chrome_bookmarks(&mut self, shown: u32) {
        if shown != self.chrome_bookmarks {
            tracing::debug!(shown, "bookmarks bar reported");
            self.chrome_bookmarks = shown;
        }
    }

    /// How many bookmarks the bookmarks bar shows, as the toolbar document
    /// last reported it.
    pub fn chrome_bookmarks(&self) -> u32 {
        self.chrome_bookmarks
    }

    /// Number of the last state snapshot sent to the toolbar.
    pub fn chrome_rev(&self) -> u64 {
        self.chrome_rev
    }

    /// The toolbar's height as last reported, and the number of the state
    /// snapshot it was measured for.
    pub fn chrome_layout(&self) -> (f64, u64) {
        (self.chrome_height.height, self.chrome_height.rev)
    }

    /// The next state snapshot for the toolbar, numbered.
    pub fn next_snapshot(&mut self, core: &Core) -> Value {
        self.chrome_rev += 1;
        let mut snapshot = self.toolbar_state(core);
        self.chrome_tabs.write(self.strip.tabs(), &mut snapshot);
        snapshot["rev"] = json!(self.chrome_rev);
        if let Some(pins) = self.chrome_pins.update(
            core.extension_rev,
            &core.extensions_installed,
            &core.extension_problems,
            core.extension_state(),
            self.private,
        ) {
            snapshot["extensions"] = pins;
        }
        // The bookmarks bar, with its sites' icons, only when it changed
        // since the toolbar was last sent it: it is most of a state's
        // weight, and a state is sent many times a second.
        if self.chrome_bookmarks_rev != Some(core.bookmarks_rev) {
            self.chrome_bookmarks_rev = Some(core.bookmarks_rev);
            snapshot["bookmarks_bar"] = json!(core.bookmarks_bar);
            snapshot["bookmarks_more"] = json!(core.bookmarks_more);
            snapshot["bookmarks_other"] = json!(core.bookmarks_other);
            snapshot["bookmark_icons"] = core.bookmark_icons();
            snapshot["bookmarks_rev"] = json!(core.bookmarks_rev);
        }
        snapshot
    }

    pub(crate) fn fill_cached_tab_icons(&mut self, core: &Core) {
        if !self.private
            && !core.favicons.is_empty()
            && self
                .strip
                .fill_missing_favicons(|url| core.favicon_for_url(url).cloned())
        {
            // Rebuild once on warmup so existing rows also receive the images.
            self.chrome_tabs = ToolbarTabs::default();
        }
    }

    /// A new or recovering toolbar needs a complete baseline for both lists.
    pub fn forget_toolbar_state(&mut self) {
        self.chrome_tabs = ToolbarTabs::default();
        self.chrome_bookmarks_rev = None;
        self.chrome_pins = Default::default();
    }

    /// When the toolbar is to be sent its state next, if it is to be sent
    /// one: states are sent at most every [`STATE_GAP`].
    pub fn flush_due(&self, core: &Core) -> Option<Instant> {
        (self.state_wanted(core) && self.chrome_token.is_some()).then(|| {
            self.last_flush
                .map_or_else(Instant::now, |at| at + STATE_GAP)
        })
    }

    /// Does the toolbar need a new state (see [`toolbar_wants_state`])?
    fn state_wanted(&self, core: &Core) -> bool {
        toolbar_wants_state(
            self.dirty,
            core.settings.show_bookmarks_bar,
            self.chrome_bookmarks_rev,
            core.bookmarks_rev,
        )
    }

    pub fn mark_dirty(&mut self) {
        self.dirty = true;
    }

    fn tab_changed(&mut self) {
        self.dirty = true;
        self.session_dirty = true;
    }

    /// Creates the WebView of a tab if it does not exist yet.
    fn ensure_view(&mut self, core: &mut Core, id: TabId) -> bool {
        if self.views.contains_key(&id) {
            return true;
        }
        let Some(tab) = self.strip.get(id) else {
            return false;
        };
        let context_name = tab.context.clone();
        let display_url = tab.url.clone();
        let zoom = tab.zoom;
        let muted = tab.muted;
        if let Err(err) = core.ensure_context(&context_name) {
            tracing::error!(%err, context = %context_name, "cannot create network context");
            return false;
        }
        let held_back = held_back(core.route_paused, &context_name, &display_url);
        let platform_url = if held_back {
            // Not until the restart: see `ProxyService::route_paused`.
            if let Some(tab) = self.strip.get_mut(id) {
                tab.error = Some(PAUSED_CODE.to_string());
                tab.loading = false;
            }
            Some(self.paused_page_url(core, &display_url))
        } else {
            (!display_url.is_empty()).then(|| core.to_platform_url(&display_url, self.private))
        };
        if !self.private && context_name == DEFAULT_CONTEXT {
            if let Some(kinds) = core.pending_exit_clear.take() {
                // Before any page of this run can be loaded with that data.
                tracing::info!(
                    ?kinds,
                    "the previous run did not exit cleanly: clearing what it was to clear on exit"
                );
                self.spare = None;
                self.chrome_view()
                    .clear_browsing_data_blocking(kinds, std::time::Duration::from_secs(3));
            }
        }
        let started = Instant::now();
        // A view prepared ahead of need saves the creation of one.
        if context_name == DEFAULT_CONTEXT {
            if let Some(view) = self.spare.take() {
                // (Its place and visibility are set when the tab is shown.)
                if let Some(url) = &platform_url {
                    view.navigate(url);
                }
                core.metrics
                    .record_prepared_view_used(started.elapsed().as_secs_f64() * 1000.0);
                core.spare_wanted = true;
                tracing::debug!("spare view taken by a tab");
                self.install_view(id, view, zoom, muted, &display_url);
                return true;
            }
        }
        let view_id = core.allocate_view_id();
        let sink = core.sink(self.window.id(), view_id);
        let spec = ContentSpec {
            id: view_id,
            url: platform_url,
            bounds: self.layout_now().content(),
            visible: false,
            private: self.private,
            flavor: core.flavor,
            settings: core.content_settings(),
        };
        let created = {
            let parent = self.parent();
            let Some(context) = core.contexts.get_mut(&context_name) else {
                return false;
            };
            create_content_view(&parent, context, spec, sink)
        };
        let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
        match created {
            Ok(view) => {
                core.metrics.record_webview_creation(elapsed_ms);
                if !view.filters_settled() {
                    core.filter_work = true;
                }
                self.install_view(id, view, zoom, muted, &display_url);
                true
            }
            Err(err) => {
                tracing::error!(%err, "failed to create a tab WebView");
                if let Some(tab) = self.strip.get_mut(id) {
                    tab.state = TabState::Crashed;
                    tab.loading = false;
                }
                false
            }
        }
    }

    /// Makes `view` the WebView of tab `id`.
    fn install_view(
        &mut self,
        id: TabId,
        view: ContentView,
        zoom: f64,
        muted: bool,
        display_url: &str,
    ) {
        if (zoom - 1.0).abs() > 0.005 {
            view.zoom(zoom);
        }
        if muted {
            let _ = view.set_muted(true);
        }
        self.view_tabs.insert(view.id, id);
        self.views.insert(id, view);
        let meta = self.nav.entry(id).or_default();
        meta.started = Some(Instant::now());
        meta.pending_url = Some(display_url.to_string());
        if let Some(tab) = self.strip.get_mut(id) {
            tab.state = TabState::Live;
            tab.sleep_pending = false;
            tab.input_check = InputCheck::Unchecked;
            tab.loading = !display_url.is_empty();
        }
        // A popup opened earlier must stay above the new WebView.
        if let (Some(overlay), Some(open)) = (&self.overlay, &self.overlay_open) {
            if open.shown {
                overlay.raise();
            }
        }
    }

    /// Creates the spare view when the setting asks for one and there is
    /// none. Called while the window is idle; costs one WebView creation
    /// then, so that the next new tab does not.
    pub fn prepare_spare_view(&mut self, core: &mut Core) {
        if !can_prepare_spare_view(
            self.spare.is_some(),
            core.settings.preload_new_tab,
            core.memory_short,
            core.pending_exit_clear.is_some(),
        ) || core.ensure_context(DEFAULT_CONTEXT).is_err()
        {
            return;
        }
        let view_id = core.allocate_view_id();
        let spec = ContentSpec {
            id: view_id,
            // No address: the view holds the engine's initial empty
            // document, which the tab's first navigation replaces.
            url: None,
            bounds: self.layout_now().content(),
            visible: false,
            private: self.private,
            flavor: core.flavor,
            settings: core.content_settings(),
        };
        let sink = core.sink(self.window.id(), view_id);
        let started = Instant::now();
        let created = {
            let parent = self.parent();
            let Some(context) = core.contexts.get_mut(DEFAULT_CONTEXT) else {
                return;
            };
            create_content_view(&parent, context, spec, sink)
        };
        match created {
            Ok(view) => {
                core.metrics
                    .record_webview_creation(started.elapsed().as_secs_f64() * 1000.0);
                if !view.filters_settled() {
                    core.filter_work = true;
                }
                tracing::debug!("spare view prepared");
                self.spare = Some(view);
            }
            Err(err) => tracing::debug!(%err, "cannot prepare a spare view"),
        }
    }

    /// Registers a further portion of the request filters of this window's
    /// views with the engine: at most `budget` calls, the active tab first.
    /// Returns the calls made and whether more remain.
    pub fn pump_filters(&self, budget: usize) -> (usize, bool) {
        let active = self.strip.active_id().and_then(|id| self.views.get(&id));
        let others = self.views.values().chain(self.spare.iter());
        let mut used = 0;
        let mut more = false;
        for view in active.into_iter().chain(others) {
            if used < budget {
                used += view.pump_filters(budget - used);
            }
            more |= !view.filters_settled();
        }
        (used, more)
    }

    /// Lets go of the spare view (settings it was created with changed, or
    /// the window is not the one in use).
    pub fn drop_spare_view(&mut self) {
        if self.spare.take().is_some() {
            tracing::debug!("spare view dropped");
        }
    }

    pub fn has_spare_view(&self) -> bool {
        self.spare.is_some()
    }

    /// Is the spare view there and done with its start-up work?
    pub fn spare_view_is_idle(&self) -> bool {
        self.spare.as_ref().is_some_and(|view| {
            // CEF creates the browser asynchronously. The initial about:blank
            // must commit before its renderer belongs to the idle baseline.
            #[cfg(windows)]
            if !view.document_ready() {
                return false;
            }
            view.filters_settled()
        })
    }

    /// Takes a tab's WebView away from it. The view is destroyed - unless it
    /// is downloading: then it is kept until the transfer is over, but only
    /// as the owner of that transfer. Its page is replaced by a blank one
    /// and silenced, so that nothing of a closed tab goes on running, and
    /// whatever the page was still asking the user (permissions, a blocked
    /// popup) is withdrawn.
    pub(super) fn remove_view(&mut self, id: TabId) {
        if let Some(tab) = self.strip.get_mut(id) {
            tab.capture = 0;
        }
        self.forget_tab_requests(id);
        self.forget_tab_logins(id);
        if let Some(view) = self.views.remove(&id) {
            self.view_tabs.remove(&view.id);
            view.set_visible(false);
            if view_has_downloads(&view) {
                view.park();
                self.detached.insert(view.id, view);
            }
        }
    }

    /// Withdraws what the page of a tab was asking the user: the document
    /// that asked is gone (replaced, or its view destroyed), and an answer
    /// given now would be an answer to nobody - or to somebody else.
    pub(super) fn forget_tab_requests(&mut self, id: TabId) {
        self.forget_requests(id, false);
    }

    /// Like [`BrowserWindow::forget_tab_requests`], for a tab that has only
    /// loaded another document: a question about opening an application
    /// stays (see [`Infobars::forget_tab_keeping`]).
    pub(super) fn forget_page_requests(&mut self, id: TabId) {
        self.forget_requests(id, true);
        // A replaced document cannot inherit the old page's answer, even
        // when both documents use the same content view in a background tab.
        if let Some(tab) = self.strip.get_mut(id) {
            tab.input_check = InputCheck::Unchecked;
        }
    }

    fn forget_requests(&mut self, id: TabId, keep_external: bool) {
        self.recent_find.remove(id);
        self.settings_index.take_if(|(tab, _, _)| *tab == id);
        if self.strip.active_id() == Some(id) && self.find.open {
            if !keep_external {
                if let Some(view) = self.view(id) {
                    view.find_stop();
                }
            }
            self.find = FindState::default();
            self.mark_dirty();
        }
        let (pending, changed) = self.infobars.forget_tab_keeping(id, keep_external);
        if let Some(view) = self.views.get(&id) {
            for request in pending {
                // Neither granted nor remembered.
                view.resolve_permission(request, Some(false));
            }
        }
        if changed {
            self.dirty = true;
        }
        self.blocked_popups.remove(&id);
        self.forget_fill_offer(id);
        if !keep_external {
            self.pending_logins.remove(&id);
        }
    }

    /// A popup a page asked for without a user gesture was not opened. The
    /// user is told, and can open it after all - in the tab that asked: the
    /// notice is shown with that tab only, so that "open" is never pressed
    /// for one site while another is on screen.
    pub(super) fn note_blocked_popup(&mut self, id: TabId, url: String) {
        let page = self
            .strip
            .get(id)
            .map(|tab| tab.url.clone())
            .unwrap_or_default();
        let blocked = self.blocked_popups.entry(id).or_default();
        // Only the latest is offered; the count says how many there were.
        blocked.count = blocked.count.saturating_add(1);
        blocked.url = url;
        let count = blocked.count;
        self.infobars.note_blocked_popup(id, &page, count);
        self.dirty = true;
    }

    /// Asks the user - in the window's notice bar, not in the page that
    /// made the request - whether proxies are to be written to a file
    /// together with their passwords.
    pub fn ask_export_with_passwords(
        &mut self,
        core: &Core,
        pending: crate::proxy::commands::PendingExport,
        count: usize,
    ) {
        use crate::proxy::commands::PendingExport;
        let (key, params) = match &pending {
            PendingExport::List { .. } => (
                "infobar.export_passwords",
                json!({"count":count,"folder":core.download_dir().to_string_lossy()}),
            ),
            PendingExport::Transfer {
                links,
                folder,
                password,
                ..
            } => (
                if password.is_some() {
                    "infobar.export_archive"
                } else {
                    "infobar.export_plain_archive"
                },
                json!({"count":count,"links":links.len(),"folder":folder.to_string_lossy()}),
            ),
        };
        self.proxy_export = Some(pending);
        self.remove_infobars_tagged("export-passwords");
        self.add_infobar(
            "danger",
            "export-passwords",
            key,
            params,
            vec![InfobarAction {
                id: "export".into(),
                label_key: "infobar.export_save".into(),
                primary: true,
            }],
        );
    }

    /// The user answered the notice of [`Self::ask_export_with_passwords`].
    pub fn finish_export_with_passwords(&mut self, core: &Core, confirmed: bool) {
        let Some(pending) = self.proxy_export.take() else {
            return;
        };
        if !confirmed {
            return;
        }
        use crate::proxy::commands::{self, PendingExport};
        let (ids, format) = match pending {
            PendingExport::Transfer {
                ids,
                links,
                password,
                folder,
            } => return commands::save_archive(core, self, ids, links, password, folder),
            PendingExport::List { ids, format } => (ids, format),
        };
        match commands::write_confirmed_export(core, &ids, format) {
            // The folder was named when the user was asked; the notice
            // names the file.
            Ok((path, count)) => self.toast(
                "ok",
                "toast.export_saved",
                json!({
                    "count": count,
                    "file": path.file_name().map(|name| name.to_string_lossy()),
                }),
            ),
            Err(err) => {
                tracing::warn!(%err, "cannot write the proxy export");
                self.toast("danger", "toast.export_failed", json!({}));
            }
        }
    }

    /// Takes the popup that was blocked for a tab last, if the user asks for
    /// it after all.
    pub(super) fn take_blocked_popup(&mut self, id: TabId) -> Option<String> {
        self.blocked_popups.remove(&id).map(|blocked| blocked.url)
    }

    /// May the page of `id` open another tab right now? Each request has a
    /// user gesture behind it (the engine grants one window per gesture), so
    /// this only stops the pathological case - and must leave room for a
    /// person opening a row of links in new tabs as fast as they can click.
    pub(super) fn popup_allowance(&mut self, id: TabId) -> bool {
        const WINDOW: std::time::Duration = std::time::Duration::from_secs(5);
        const MAX_IN_WINDOW: usize = 20;
        let now = Instant::now();
        let recent = self.popup_times.entry(id).or_default();
        recent.retain(|at| now.duration_since(*at) < WINDOW);
        if recent.len() >= MAX_IN_WINDOW {
            return false;
        }
        recent.push(now);
        true
    }

    // ----------------------------------------------------------------- tabs --

    fn tab_for_site(&mut self, core: &Core, display_url: &str) -> Tab {
        let mut tab = Tab::new(self.strip.allocate_id(), display_url);
        let host = navigation::host_of(display_url);
        tab.favicon = core.favicon_for_host(&host).cloned();
        // A site opens at the zoom and the volume chosen for it - set here:
        // the tab starts with its address, so no change of site follows.
        if let Some(zoom) = core.site_zoom.get(&host) {
            tab.zoom = *zoom;
        }
        tab.volume = super::volume::volume_for_site(core.site_volume.get(&host).copied());
        if !self.private && !host.is_empty() && core.site_muted.contains(&host) {
            tab.muted = true;
        }
        tab
    }

    /// Restore saved tabs into an already open window; only the selected
    /// restored tab needs a view now.
    pub(crate) fn append_saved_session(
        &mut self,
        core: &mut Core,
        saved: &crate::tabs::session::SessionWindow,
        activate: bool,
    ) {
        let count = self.strip.len();
        let selected = crate::tabs::session::append_saved_tabs(
            &mut self.strip,
            saved,
            &core.site_volume,
            |url| core.favicon_for_url(url).cloned(),
        );
        if let Some(id) = selected.filter(|_| activate) {
            self.activate_tab(core, id);
        } else if self.strip.len() != count {
            self.tab_changed();
        }
    }

    /// Adds a tab that loads only when it is first shown: no WebView is made
    /// for it now (a restored session can hold dozens).
    pub fn add_unloaded_tab(
        &mut self,
        core: &Core,
        display_url: &str,
        title: &str,
        context: &str,
    ) -> TabId {
        let mut tab = self.tab_for_site(core, display_url);
        let id = tab.id;
        if context != DEFAULT_CONTEXT {
            tab.context = context.to_string();
        }
        if !title.is_empty() {
            tab.title = title.to_string();
        }
        self.strip.insert(tab, InsertAt::End, false);
        self.dirty = true;
        self.session_dirty = true;
        id
    }

    /// Adds a tab showing `display_url`. Foreground tabs are activated;
    /// background tabs start loading right away.
    pub fn open_tab(
        &mut self,
        core: &mut Core,
        display_url: &str,
        at: InsertAt,
        activate: bool,
        opener: Option<TabId>,
        context: &str,
    ) -> TabId {
        let mut tab = self.tab_for_site(core, display_url);
        let id = tab.id;
        tab.opener = opener;
        if context != DEFAULT_CONTEXT {
            tab.context = context.to_string();
        }
        tab.last_active_ms = now_ms();
        self.strip.insert(tab, at, false);
        core.metrics.count_tab_created();
        if activate {
            self.activate_tab(core, id);
        } else {
            self.ensure_view(core, id);
        }
        self.tab_changed();
        id
    }

    /// Attaches a CEF popup view adopted inside `on_before_popup` (preserving
    /// `window.opener` and `postMessage` for OAuth/3DS flows) as a normal tab.
    pub fn open_attached_popup(
        &mut self,
        core: &mut Core,
        display_url: &str,
        view: ContentView,
        activate: bool,
        opener: TabId,
    ) -> TabId {
        let context = self.context_of(Some(opener));
        let mut tab = self.tab_for_site(core, display_url);
        let id = tab.id;
        tab.opener = Some(opener);
        tab.context = context;
        tab.last_active_ms = now_ms();
        let zoom = tab.zoom;
        self.strip.insert(tab, InsertAt::AfterOpener(opener), false);
        core.metrics.count_tab_created();
        core.view_windows.insert(view.id, self.window.id());
        let content = self.layout_now().content();
        view.set_bounds(content);
        if !view.filters_settled() {
            core.filter_work = true;
        }
        self.install_view(id, view, zoom, false, display_url);
        if activate {
            self.activate_tab(core, id);
        }
        self.tab_changed();
        id
    }

    pub fn activate_tab(&mut self, core: &mut Core, id: TabId) {
        if self.strip.get(id).is_none() {
            return;
        }
        let started = Instant::now();
        let previous = self.strip.active_id();
        // The line spoke of the tab that goes back.
        if previous != Some(id) {
            self.show_status("", false);
        }
        // A plain switch: both tabs already have their views.
        let plain_switch = previous != Some(id)
            && self.views.contains_key(&id)
            && previous.is_some_and(|p| self.views.contains_key(&p));
        if previous != Some(id) {
            self.close_overlay(core, "another tab was activated");
            self.close_extension_popup("another tab was activated", false);
            if self.find.open {
                self.remember_find();
                if let Some(view) = self.active_view() {
                    view.find_stop();
                }
                self.find = FindState::default();
            }
            // The tab being left may still report its page-fullscreen
            // document exiting fullscreen after it is no longer active -
            // that report is dropped (ViewEvent::Fullscreen is only ever
            // applied for the active tab), so page_fullscreen would
            // otherwise stay stuck true, with no tab actually in it, for
            // the rest of the session. A newly active tab cannot already be
            // in page fullscreen (a hidden document cannot enter it), so
            // this is always correct, never premature.
            self.set_page_fullscreen(false);
        }
        self.strip.activate_at(id, now_ms());
        let mut shown = false;
        let mut timing = [0.0f64; 2];
        if self.ensure_view(core, id) {
            let content = self.layout_now().content();
            let epoch = self.layout_epoch;
            let was_sleeping = self.strip.get(id).map(|t| t.state) == Some(TabState::Sleeping);
            if let Some(view) = self.views.get(&id) {
                if was_sleeping {
                    // Only a sleeping tab was told to give memory back.
                    view.resume();
                    view.set_low_memory(false);
                }
                let mark = Instant::now();
                view.place(content, epoch);
                timing[0] = mark.elapsed().as_secs_f64() * 1000.0;
                // The new view goes on top of the previous one, which stays
                // where it is for a moment: the window never shows a gap
                // between the two, and hiding the old view is not in the way
                // of showing the new one.
                let mark = Instant::now();
                view.raise();
                view.set_visible(!self.minimized);
                // A popup that is open stays above the tab.
                if let (Some(overlay), Some(open)) = (&self.overlay, &self.overlay_open) {
                    if open.shown {
                        overlay.raise();
                    }
                }
                timing[1] = mark.elapsed().as_secs_f64() * 1000.0;
                self.focus_later.set(!self.minimized);
                core.focus_pending |= !self.minimized;
                shown = !self.minimized;
            }
            if was_sleeping {
                if let Some(tab) = self.strip.get_mut(id) {
                    lifecycle::resume_for_activity(tab);
                }
            }
        }
        if let Some(previous) = previous.filter(|p| *p != id) {
            if shown {
                self.hide_later.push(previous);
                core.views_to_hide = true;
            } else if let Some(view) = self.views.get(&previous) {
                view.set_visible(false);
            }
        }
        if !self.hide_later.is_empty() {
            self.hide_later.retain(|tab| *tab != id);
        }
        self.update_title();
        self.tab_changed();
        if plain_switch {
            let total = started.elapsed().as_secs_f64() * 1000.0;
            core.metrics.record_tab_switch(total);
            tracing::debug!(
                place_ms = timing[0],
                show_ms = timing[1],
                total_ms = total,
                "tab switch"
            );
        }
    }

    /// Gives the keyboard focus to the tab that was just shown, unless
    /// something else has taken it since.
    pub fn focus_shown_tab(&self) {
        if self.focus_later.replace(false) {
            if let Some(view) = self.active_view() {
                let started = Instant::now();
                view.focus();
                tracing::debug!(
                    focus_ms = started.elapsed().as_secs_f64() * 1000.0,
                    "tab focused"
                );
            }
        }
    }

    /// Hides the views that a tab switch left shown underneath the active
    /// one. Called shortly after the switch.
    pub fn hide_covered_views(&mut self) {
        let active = self.strip.active_id();
        for tab in std::mem::take(&mut self.hide_later) {
            if Some(tab) != active {
                if let Some(view) = self.views.get(&tab) {
                    view.set_visible(false);
                }
            }
        }
    }

    /// Closes a tab. Queues closing the window when it was the last one.
    pub fn close_tab(&mut self, core: &mut Core, id: TabId) {
        self.close_tabs(core, &[id]);
    }

    /// Closes a sequence of tabs without waking intermediate neighbors that are
    /// themselves being closed, then activates the final surviving tab once.
    pub fn close_tabs(&mut self, core: &mut Core, ids: &[TabId]) {
        let before_active = self.strip.active_id();
        let mut closed_any = false;
        let mut active_closed = false;
        for &id in ids {
            let Some(outcome) = self.strip.close(id, now_ms()) else {
                continue;
            };
            closed_any = true;
            self.remove_view(id);
            self.popup_times.remove(&id);
            self.page_tokens.remove(&id);
            self.nav.remove(&id);
            if before_active == Some(id) || outcome.activated.is_some() {
                active_closed = true;
            }
        }
        if !closed_any {
            return;
        }
        if self.private {
            // Private windows do not remember closed tabs.
            self.strip.clear_closed();
        }
        let next_active = self.strip.active_id();
        if next_active.is_none() || active_closed {
            self.close_extension_popup("its tab was closed", false);
        }
        if active_closed && next_active != before_active {
            self.close_overlay(core, "the active tab was closed");
            if self.find.open {
                self.find = FindState::default();
            }
            self.set_page_fullscreen(false);
        }
        if let Some(next) = next_active.filter(|_| active_closed) {
            self.activate_tab(core, next);
        }
        if self.strip.is_empty() {
            self.closing = true;
            core.queue(AppAction::CloseWindow(self.id()));
        }
        self.tab_changed();
    }

    /// Reopens the most recently closed tab.
    pub fn reopen_closed_tab(&mut self, core: &mut Core) {
        self.reopen_closed_tab_at(core, 0);
    }

    /// Opens again the tab closed `nth` from the last one (0 is that one).
    pub fn reopen_closed_tab_at(&mut self, core: &mut Core, nth: usize) {
        let Some(closed) = self.strip.take_closed(nth) else {
            return;
        };
        let id = self.open_tab(
            core,
            &closed.url,
            InsertAt::Index(closed.index),
            true,
            None,
            &closed.context,
        );
        if closed.pinned {
            self.strip.set_pinned(id, true);
        }
        if let Some(tab) = self.strip.get_mut(id) {
            if !closed.title.is_empty() {
                tab.title = closed.title;
            }
        }
        self.tab_changed();
    }

    pub fn duplicate_tab(&mut self, core: &mut Core, id: TabId) {
        let Some(tab) = self.strip.get(id) else {
            return;
        };
        let (url, context, pinned) = (tab.url.clone(), tab.context.clone(), tab.pinned);
        let new_id = self.open_tab(
            core,
            &url,
            InsertAt::AfterOpener(id),
            true,
            Some(id),
            &context,
        );
        if pinned {
            self.strip.set_pinned(new_id, true);
        }
    }

    /// Moves a tab into another network context (proxy container). The tab's
    /// WebView is recreated there and the page reloads; cookies and storage
    /// belong to the container.
    pub fn set_tab_context(&mut self, core: &mut Core, id: TabId, context: &str) {
        if self.strip.get(id).is_none_or(|tab| tab.context == context) {
            return;
        }
        // An extension's window of the tab's engine does not outlive it.
        self.close_extension_popup("the tab moved to another engine", false);
        let Some(tab) = self.strip.get_mut(id) else {
            return;
        };
        tab.context = context.to_string();
        tab.state = TabState::Unloaded;
        tab.loading = false;
        let was_active = self.strip.active_id() == Some(id);
        self.remove_view(id);
        self.page_tokens.remove(&id);
        if was_active {
            self.activate_tab(core, id);
        } else {
            self.ensure_view(core, id);
        }
        self.tab_changed();
    }

    pub(crate) fn tab_activity(&self, tab: &Tab) -> lifecycle::TabActivity {
        lifecycle::TabActivity {
            is_active: self.strip.active_id() == Some(tab.id),
            has_active_download: self.view(tab.id).is_some_and(view_has_downloads),
            is_capturing: tab.capture != 0,
        }
    }

    pub(crate) fn manual_discard_action(&self, tab: &Tab) -> lifecycle::LifecycleAction {
        if self.views.contains_key(&tab.id) {
            lifecycle::manual_discard(tab, self.tab_activity(tab))
        } else {
            lifecycle::LifecycleAction::Keep
        }
    }

    /// Resume without selecting the tab if playback, a call or a download
    /// starts while Chromium is freezing a background document.
    pub(super) fn wake_for_work(&mut self, id: TabId) {
        if self
            .strip
            .get_mut(id)
            .is_some_and(lifecycle::resume_for_activity)
        {
            if let Some(view) = self.views.get(&id) {
                view.resume();
                view.set_low_memory(false);
            }
            self.mark_dirty();
        }
    }

    /// Unloads a background tab's WebView; it reloads when activated.
    pub fn discard_tab(&mut self, core: &mut Core, id: TabId) -> bool {
        if core.memory_short {
            self.drop_spare_view();
        }
        if self.strip.active_id() == Some(id)
            || self.strip.get(id).is_none_or(|tab| tab.sleep_pending)
            || self.views.get(&id).is_none_or(view_has_downloads)
        {
            return false;
        }
        self.remove_view(id);
        self.page_tokens.remove(&id);
        if let Some(tab) = self.strip.get_mut(id) {
            tab.state = TabState::Unloaded;
            tab.loading = false;
            tab.audible = false;
            tab.can_go_back = false;
            tab.can_go_forward = false;
        }
        core.metrics.count_tab_discarded();
        self.dirty = true;
        true
    }

    /// Background maintenance asks for a probe only.
    pub fn check_input(&mut self, core: &Core, id: TabId) {
        self.probe_input(core, id, None);
    }

    /// The Performance page can request unloading after a successful probe.
    /// No browser or UI thread waits for the renderer to answer.
    pub(crate) fn probe_input(&mut self, core: &Core, id: TabId, unload: Option<Responder>) {
        let window = self.id();
        let Some(view) = self.views.get(&id) else {
            return;
        };
        let Some(tab) = self.strip.get_mut(id) else {
            return;
        };
        let view_id = view.id;
        let document = self.nav.get(&id).map_or(0, |meta| meta.document);
        let since_ms = now_ms();
        tab.input_check = InputCheck::Pending { since_ms };
        let events = core.events.clone();
        view.eval_with_result(lifecycle::UNSAVED_INPUT_PROBE, move |answer: String| {
            let holds_input = lifecycle::answer_holds_input(&answer);
            let unload = unload.clone();
            let _ = events.send_event(UserEvent::Task(Box::new(move |app| {
                let discarded = app.windows.get_mut(&window).is_some_and(|win| {
                    if win.view(id).map(|view| view.id) != Some(view_id) {
                        return false;
                    }
                    let current_document = win.nav.get(&id).map_or(0, |meta| meta.document);
                    let clean = win.strip.get_mut(id).is_some_and(|tab| {
                        finish_document_input_check(
                            tab,
                            document,
                            current_document,
                            since_ms,
                            now_ms(),
                            holds_input,
                        )
                    });
                    // A call or download may have started while waiting.
                    clean
                        && unload.is_some()
                        && win.strip.get(id).is_some_and(|tab| {
                            win.manual_discard_action(tab) == lifecycle::LifecycleAction::Discard
                        })
                        && win.discard_tab(&mut app.core, id)
                });
                if let Some(reply) = unload {
                    reply.send(Ok(json!({ "discarded": discarded })));
                }
            })));
        });
    }

    /// Suspends a background tab's page.
    pub fn sleep_tab(&mut self, core: &mut Core, id: TabId) -> bool {
        if self.strip.active_id() == Some(id) {
            return false;
        }
        let Some(view) = self.views.get(&id) else {
            return false;
        };
        let window = self.id();
        let view_id = view.id;
        let asked_ms = now_ms();
        let events = core.events.clone();
        // The request fails outright on an older WebView2 runtime that lacks
        // the interface it needs (a real, expected case - see host.rs); then
        // nothing changes. Otherwise the engine answers later.
        let asked = view.suspend(move |suspended| {
            let _ = events.send_event(UserEvent::Task(Box::new(move |app| {
                if let Some(win) = app.windows.get_mut(&window) {
                    if win.view(id).map(|view| view.id) == Some(view_id) {
                        win.sleep_answered(&mut app.core, id, asked_ms, suspended);
                    }
                }
            })));
        });
        if !asked {
            return false;
        }
        if let Some(tab) = self.strip.get_mut(id) {
            tab.state = TabState::Sleeping;
            tab.sleep_asked_ms = asked_ms;
            tab.sleep_pending = true;
        }
        self.dirty = true;
        true
    }

    /// The engine's answer to `sleep_tab`. A suspended page is also asked
    /// to give memory back (activate_tab undoes both, since the tab is
    /// Sleeping). A page the engine would not suspend runs on, so the tab
    /// is live again, and a later pass of the housekeeping may ask again.
    /// An answer to an earlier request - the tab was woken, unloaded or put
    /// to sleep again since - changes nothing.
    pub fn sleep_answered(&mut self, core: &mut Core, id: TabId, asked_ms: i64, suspended: bool) {
        let Some(tab) = self.strip.get_mut(id) else {
            return;
        };
        if !lifecycle::finish_sleep(tab, asked_ms, suspended) {
            return;
        }
        if suspended {
            if let Some(view) = self.views.get(&id) {
                view.set_low_memory(true);
            }
            core.metrics.count_tab_slept();
        } else {
            core.metrics.count_tab_sleep_refused();
            tracing::debug!(tab = id, "the engine did not suspend the page: it runs on");
            self.dirty = true;
        }
    }

    // ------------------------------------------------------------ navigation --

    /// Turns address-bar input into a display URL, without navigating.
    pub fn resolve_to_display(&mut self, core: &mut Core, input: &str) -> Option<String> {
        let options = ResolveOptions {
            allow_file_urls: core.settings.file_urls_enabled,
        };
        match resolve_input(input, &core.search_engine(), &options) {
            NavTarget::Url { url, .. } | NavTarget::Search { url, .. } => Some(url),
            NavTarget::Internal { display } => Some(display),
            NavTarget::Blocked(_) => None,
        }
    }

    /// Navigates a tab to whatever `input` means (URL, search, internal page).
    pub fn navigate_input(&mut self, core: &mut Core, id: TabId, input: &str, typed: bool) {
        let options = ResolveOptions {
            allow_file_urls: core.settings.file_urls_enabled,
        };
        match resolve_input(input, &core.search_engine(), &options) {
            NavTarget::Url {
                url,
                https_upgraded,
            } => {
                // HTTPS first - unless this site had none a moment ago.
                let http_only = core.http_only_hosts.contains(&navigation::host_of(&url));
                if https_upgraded && http_only {
                    let url = navigation::omnibox::http_fallback(&url).unwrap_or(url);
                    self.navigate_display(core, id, &url, typed, false);
                } else if let Some(https) = (!https_upgraded && !http_only)
                    .then(|| navigation::https_first(&url))
                    .flatten()
                {
                    self.navigate_display(core, id, &https, typed, true);
                    self.nav.entry(id).or_default().http_asked = true;
                } else {
                    self.navigate_display(core, id, &url, typed, https_upgraded);
                }
            }
            NavTarget::Search { url, .. } => self.navigate_display(core, id, &url, typed, false),
            NavTarget::Internal { display } => {
                self.navigate_display(core, id, &display, typed, false)
            }
            NavTarget::Blocked(BlockReason::Empty) => {}
            NavTarget::Blocked(reason) => {
                tracing::info!(?reason, "address bar input was not navigated");
                self.toast("warn", "toast.blocked_scheme", json!({}));
            }
        }
    }

    /// Navigates a tab to a display URL as a browser-initiated navigation.
    pub fn navigate_display(
        &mut self,
        core: &mut Core,
        id: TabId,
        display_url: &str,
        typed: bool,
        https_upgraded: bool,
    ) {
        let Some(tab) = self.strip.get_mut(id) else {
            return;
        };
        tab.url = display_url.to_string();
        tab.loading = true;
        tab.error = None;
        tab.security = navigation::display_url(display_url).security;
        let meta = self.nav.entry(id).or_default();
        meta.started = Some(Instant::now());
        meta.typed = typed;
        meta.https_upgraded = https_upgraded;
        meta.http_asked = false;
        meta.pending_url = Some(display_url.to_string());
        meta.cert_error_host = None;
        meta.restart_after_error_page = std::mem::take(&mut meta.error_page_due)
            .then(|| (display_url.to_string(), typed, https_upgraded));
        let context = self.context_of(Some(id));
        if held_back(core.route_paused, &context, display_url) && self.views.contains_key(&id) {
            self.show_paused_page(core, id, display_url);
            self.tab_changed();
            return;
        }
        let platform = core.to_platform_url(display_url, self.private);
        if let Some(view) = self.views.get(&id) {
            view.navigate(&platform);
        } else if self.strip.active_id() == Some(id) {
            self.activate_tab(core, id);
        } else {
            self.ensure_view(core, id);
        }
        self.tab_changed();
    }

    /// Opens a display URL according to a disposition.
    pub fn open_url(
        &mut self,
        core: &mut Core,
        display_url: &str,
        disposition: Disposition,
        opener: Option<TabId>,
    ) {
        match (disposition, self.strip.active_id()) {
            (Disposition::Current, Some(active)) => {
                self.navigate_display(core, active, display_url, false, false)
            }
            (Disposition::Background, _) => {
                let at = opener.map(InsertAt::AfterOpener).unwrap_or(InsertAt::End);
                let context = self.context_of(opener);
                self.open_tab(core, display_url, at, false, opener, &context);
            }
            (Disposition::NewWindow, _) if self.context_of(opener) == DEFAULT_CONTEXT => {
                core.queue(AppAction::NewWindow {
                    private: self.private,
                    urls: vec![display_url.to_string()],
                });
            }
            _ => {
                let at = opener.map(InsertAt::AfterOpener).unwrap_or(InsertAt::End);
                let context = self.context_of(opener);
                self.open_tab(core, display_url, at, true, opener, &context);
            }
        }
    }

    fn context_of(&self, tab: Option<TabId>) -> String {
        tab.and_then(|id| self.strip.get(id))
            .map(|t| t.context.clone())
            .unwrap_or_else(|| DEFAULT_CONTEXT.to_string())
    }

    /// Shows the error page in place of a failed navigation.
    pub fn show_error_page(
        &mut self,
        core: &mut Core,
        id: TabId,
        failed_url: &str,
        code: &str,
        detail: &str,
    ) {
        let mut url = internal::error_page_url(core.flavor, failed_url, code, detail);
        append_ui_query(&mut url, &core.ui_query(self.private));
        if let Some(tab) = self.strip.get_mut(id) {
            tab.error = Some(code.to_string());
            tab.url = failed_url.to_string();
            tab.loading = false;
            tab.title = navigation::fallback_title(failed_url);
        }
        if let Some(view) = self.views.get(&id) {
            // Replace the failed entry instead of adding one, so that Back
            // leaves the error instead of retrying it.
            view.navigate_replacing(&url);
            let meta = self.nav.entry(id).or_default();
            meta.error_page_due = true;
            meta.restart_after_error_page = None;
        }
        self.dirty = true;
    }

    fn paused_page_url(&self, core: &Core, display_url: &str) -> String {
        let mut url = internal::error_page_url(core.flavor, display_url, PAUSED_CODE, "");
        append_ui_query(&mut url, &core.ui_query(self.private));
        url
    }

    /// Puts the "not until the restart" page into a tab in place of
    /// `display_url`, which stays the tab's address (and is what the tab
    /// loads after the restart).
    fn show_paused_page(&mut self, core: &mut Core, id: TabId, display_url: &str) {
        let url = self.paused_page_url(core, display_url);
        if let Some(tab) = self.strip.get_mut(id) {
            tab.error = Some(PAUSED_CODE.to_string());
            tab.url = display_url.to_string();
            tab.loading = false;
            tab.title = navigation::fallback_title(display_url);
        }
        self.nav.entry(id).or_default().pending_url = None;
        if let Some(view) = self.views.get(&id) {
            // A navigation of the browser's own, not a script in the page:
            // the page that is there is exactly what must go.
            view.navigate(&url);
        }
        self.dirty = true;
    }

    /// The settings now forbid direct connections, and the engine of this
    /// run is not behind the gateway: every ordinary tab that shows a page
    /// gives it up, so that nothing of it goes on talking to the network the
    /// old way. Tabs bound to a proxy keep going through their own gateway.
    pub fn pause_default_tabs(&mut self, core: &mut Core) {
        let held: Vec<(TabId, String)> = self
            .strip
            .tabs()
            .iter()
            .filter(|tab| held_back(core.route_paused, &tab.context, &tab.url))
            .map(|tab| (tab.id, tab.url.clone()))
            .collect();
        for (id, url) in held {
            if self.views.contains_key(&id) {
                self.show_paused_page(core, id, &url);
            }
        }
        // A view prepared for the next tab is blank; nothing to do there.
        self.tab_changed();
    }

    // ------------------------------------------------------------- UI state --

    fn update_title(&mut self) {
        let active_title = self.strip.active().map_or("", |tab| tab.title.as_str());
        let title = window_title(active_title);
        self.window.set_title(&title);
    }

    pub fn set_title_for_active(&mut self) {
        self.update_title();
    }

    /// Fields sent every time. The tab strip and bookmarks are added by next_snapshot.
    fn toolbar_state(&self, core: &Core) -> Value {
        let active = self.strip.active();
        let meta = active.and_then(|tab| self.nav.get(&tab.id));
        // Whether the page in the active tab is protected: the shield
        // follows the switch of its site, not only the global one.
        let protection = page_protected(&core.filter, active.map_or("", |tab| tab.url.as_str()));
        let nav = match active {
            Some(tab) => {
                let mut display = navigation::display_url(&tab.url);
                if meta
                    .and_then(|m| m.cert_error_host.as_deref())
                    .is_some_and(|host| !host.is_empty() && host == navigation::host_of(&tab.url))
                {
                    display.security = navigation::Security::CertificateError;
                }
                json!({
                    "can_back": tab.can_go_back,
                    "can_forward": tab.can_go_forward,
                    "loading": tab.loading,
                    "display": display,
                    "zoom": tab.zoom,
                    "bookmarked": meta.map(|m| m.bookmarked).unwrap_or(false),
                    "can_bookmark": crate::bookmarks::is_allowed_url(&tab.url) && tab.url != "velocity://newtab",
                    "blocked": tab.blocked,
                    "error": tab.error,
                })
            }
            None => json!({
                "can_back": false, "can_forward": false, "loading": false,
                "display": navigation::display_url(""), "zoom": 1.0,
                "bookmarked": false, "can_bookmark": false, "blocked": 0, "error": null,
            }),
        };
        let mut snapshot = json!({
            "active": self.strip.active_id(),
            "window": {
                "maximized": self.window.is_maximized(),
                "fullscreen": self.fullscreen || self.page_fullscreen,
                "private": self.private,
            },
            "settings": {
                "show_bookmarks_bar": core.settings.show_bookmarks_bar,
                "show_home_button": core.settings.show_home_button,
            },
            "privacy": { "protection": protection },
            "profile": { "name": core.profile.name, "color": core.profile.color },
            "infobars": self
                .infobars
                .iter()
                .filter(|bar| bar.shown_with(active.map(|tab| tab.id)))
                .collect::<Vec<_>>(),
            "find": {
                "open": self.find.open,
                "text": self.find.text,
                "matches": self.find.matches,
                "active": self.find.active,
                "counted": self.find.counted,
            },
            "overlay": self.overlay_open.as_ref().map(|o| o.kind.as_str()),
        });
        // Move existing JSON trees instead of reserializing them.
        snapshot["nav"] = nav;
        snapshot["proxy"] = core.proxy_summary(active);
        snapshot["downloads"] = core.downloads_summary(self.private);
        snapshot
    }

    /// Sends an event to the toolbar document.
    pub fn chrome_event(&self, event: &str, data: &Value) {
        if let Some(script) = self
            .chrome_token
            .as_deref()
            .and_then(|token| event_script(token, event, data))
        {
            self.chrome.eval(&script);
        }
    }

    /// Sends an event to the internal page shown in a tab (if any).
    pub fn page_event(&self, tab: TabId, event: &str, data: &Value) {
        if let (Some(token), Some(view)) = (self.page_tokens.get(&tab), self.views.get(&tab)) {
            if let Some(script) = event_script(token, event, data) {
                view.eval(&script);
            }
        }
    }

    fn send_to_internal_page(&self, page: navigation::InternalPage, event: &str, data: &Value) {
        for &tab in self.page_tokens.keys() {
            if self.strip.get(tab).is_some_and(
                |t| matches!(internal::parse_display(&t.url), Some((kind, _)) if kind == page),
            ) {
                self.page_event(tab, event, data);
            }
        }
    }

    /// Download updates only concern the toolbar and the two download lists.
    pub fn download_event(&mut self, event: &str, data: &Value) {
        self.mark_dirty();
        let popup = self.overlay_kind() == Some("downloads");
        if !popup && self.page_tokens.is_empty() {
            return;
        }
        let enriched = if event == "downloads.progress" {
            self.transfer_rates.estimate(data, Instant::now())
        } else {
            None
        };
        let payload = enriched.as_ref().unwrap_or(data);
        if popup {
            self.overlay_event(event, payload);
        }
        self.send_to_internal_page(navigation::InternalPage::Downloads, event, payload);
    }

    /// Only proxy manager pages consume check results and route changes.
    pub fn proxy_page_event(&self, event: &str, data: &Value) {
        self.send_to_internal_page(navigation::InternalPage::Proxy, event, data);
    }

    /// Sends an event to every internal page of this window.
    pub fn broadcast_page_event(&self, event: &str, data: &Value) {
        for tab in self.page_tokens.keys() {
            self.page_event(*tab, event, data);
        }
    }

    pub fn overlay_event(&self, event: &str, data: &Value) {
        if let (Some(overlay), Some(token)) = (&self.overlay, self.overlay_token.as_deref()) {
            if let Some(script) = event_script(token, event, data) {
                overlay.eval(&script);
            }
        }
    }

    /// Pushes the state snapshot to the toolbar if anything changed.
    pub fn flush(&mut self, core: &Core) {
        if !self.state_wanted(core) || self.chrome_token.is_none() {
            return;
        }
        // Changes that come in a burst (a download's progress, popups
        // opening and closing) go out as one state.
        if self.last_flush.is_some_and(|at| at.elapsed() < STATE_GAP) {
            return;
        }
        self.last_flush = Some(Instant::now());
        self.dirty = false;
        let snapshot = self.next_snapshot(core);
        tracing::debug!(
            rev = self.chrome_rev,
            bookmarks_bar = core.settings.show_bookmarks_bar,
            infobars = self.infobars.len(),
            "toolbar state sent"
        );
        self.chrome_event("state", &snapshot);
    }

    pub fn toast(&self, kind: &str, text_key: &str, params: Value) {
        self.chrome_event(
            "toast",
            &json!({ "kind": kind, "text_key": text_key, "params": params }),
        );
    }

    /// Adds an info bar of the window unless one with the same tag is
    /// already there.
    pub fn add_infobar(
        &mut self,
        kind: &str,
        tag: &str,
        text_key: &str,
        params: Value,
        actions: Vec<InfobarAction>,
    ) -> u64 {
        let (id, added) = self
            .infobars
            .add(None, kind, tag, text_key, params, actions);
        self.dirty |= added;
        id
    }

    /// Adds a bar with a box to tick (such as "Don't ask again"), whose
    /// state comes with the answer.
    pub fn add_infobar_with_checkbox(
        &mut self,
        kind: &str,
        tag: &str,
        text_key: &str,
        actions: Vec<InfobarAction>,
        checkbox: crate::browser::infobars::InfobarCheckbox,
    ) -> u64 {
        let id = self.add_infobar(kind, tag, text_key, json!({}), actions);
        self.infobars.set_checkbox(id, checkbox);
        id
    }

    /// Adds an info bar shown only while `tab` is the active tab. What a
    /// page asks the user is such a bar (see [`super::infobars`]).
    pub fn add_tab_infobar(
        &mut self,
        tab: TabId,
        kind: &str,
        tag: &str,
        text_key: &str,
        params: Value,
        actions: Vec<InfobarAction>,
    ) -> u64 {
        let (id, added) = self
            .infobars
            .add(Some(tab), kind, tag, text_key, params, actions);
        self.dirty |= added;
        id
    }

    pub fn remove_infobar(&mut self, id: u64) -> Option<Infobar> {
        let bar = self.infobars.remove(id)?;
        self.dirty = true;
        Some(bar)
    }

    pub fn remove_infobars_tagged(&mut self, tag: &str) {
        if self.infobars.remove_tagged(tag) {
            self.dirty = true;
        }
    }

    /// Records the bridge token of a document after a validated message.
    pub fn remember_token(&mut self, role: ViewRole, token: &str) {
        match role {
            ViewRole::Chrome => {
                if self.chrome_token.as_deref() != Some(token) {
                    self.forget_toolbar_state();
                    self.chrome_token = Some(token.to_string());
                    self.dirty = true;
                }
            }
            ViewRole::Overlay => self.overlay_token = Some(token.to_string()),
            ViewRole::Tab(tab) => {
                self.page_tokens.insert(tab, token.to_string());
            }
            ViewRole::Detached | ViewRole::ExtensionPopup | ViewRole::Peek => {}
        }
    }

    /// Forgets the page token of a tab (its document is being replaced).
    pub fn forget_page_token(&mut self, tab: TabId) {
        self.page_tokens.remove(&tab);
    }

    pub fn token_of(&self, role: ViewRole) -> Option<&str> {
        match role {
            ViewRole::Chrome => self.chrome_token.as_deref(),
            ViewRole::Overlay => self.overlay_token.as_deref(),
            ViewRole::Tab(tab) => self.page_tokens.get(&tab).map(String::as_str),
            ViewRole::Detached | ViewRole::ExtensionPopup | ViewRole::Peek => None,
        }
    }

    /// Evaluates a reply/event script in the document of a view.
    pub fn eval_in(&self, role: ViewRole, script: &str) {
        match role {
            ViewRole::Chrome => self.chrome.eval(script),
            ViewRole::Overlay => {
                if let Some(overlay) = &self.overlay {
                    overlay.eval(script);
                }
            }
            ViewRole::Tab(tab) => {
                if let Some(view) = self.views.get(&tab) {
                    view.eval(script);
                }
            }
            ViewRole::Detached | ViewRole::ExtensionPopup | ViewRole::Peek => {}
        }
    }

    // --------------------------------------------------------------- overlay --

    /// Creates the (hidden) popup WebView so the first popup opens instantly.
    pub fn ensure_overlay(&mut self, core: &mut Core) {
        if self.overlay.is_some() {
            return;
        }
        let id = core.allocate_view_id();
        let sink = core.sink(self.window.id(), id);
        let document = format!("overlay.html?{}", core.ui_query(self.private));
        let flavor = core.flavor;
        let devtools = core.settings.devtools_enabled;
        let appearance = core.appearance();
        let created = {
            let parent = self.parent();
            match core.default_context() {
                Ok(context) => create_ui_view(
                    &parent,
                    context,
                    UiSpec {
                        id,
                        document,
                        bounds: Rect::new(0.0, 0.0, 320.0, 200.0),
                        visible: false,
                        flavor,
                        devtools,
                        appearance,
                        rounded: true,
                    },
                    sink,
                )
                .map_err(|err| err.to_string()),
                Err(err) => Err(err),
            }
        };
        match created {
            Ok(view) => self.overlay = Some(view),
            Err(err) => tracing::error!(%err, "failed to create the popup WebView"),
        }
    }

    /// Opens a popup of `kind` anchored at `anchor` (toolbar coordinates).
    pub fn open_overlay(
        &mut self,
        core: &mut Core,
        kind: &str,
        anchor: Rect,
        align: PopupAlign,
        data: Value,
        request: Option<u64>,
    ) {
        if !anchor.is_finite() {
            return;
        }
        // The card of a tab under the pointer never takes the place of a
        // popup the user opened, and one card takes another's place.
        let open_kind = self.overlay_open.as_ref().map(|o| o.kind.as_str());
        if keeps_keyboard_away(kind) && open_kind.is_some_and(|open| !keeps_keyboard_away(open)) {
            return;
        }
        // Clicking the button of the popup that is already open closes it.
        if !keeps_keyboard_away(kind) && open_kind == Some(kind) && request.is_none() {
            self.close_overlay(core, "its button was pressed again");
            return;
        }
        self.close_overlay(core, "another popup takes its place");
        self.close_extension_popup("a popup opens", false);
        self.ensure_overlay(core);
        self.overlay_generation += 1;
        tracing::debug!(
            kind,
            generation = self.overlay_generation,
            "popup requested"
        );
        self.overlay_open = Some(OverlayOpen {
            search: None,
            kind: kind.to_string(),
            anchor,
            align,
            generation: self.overlay_generation,
            data,
            shown: false,
            request,
        });
        self.send_overlay_show();
        self.dirty = true;
    }

    fn send_overlay_show(&self) {
        let Some(open) = &self.overlay_open else {
            return;
        };
        let size = logical_size(&self.window);
        let anchor_width = match open.align {
            PopupAlign::Cover => open.anchor.width.max(420.0),
            _ => 0.0,
        };
        self.overlay_event(
            "overlay.show",
            &json!({
                "kind": open.kind,
                "data": open.data,
                "generation": open.generation,
                "max_width": (size.0 - 12.0).max(200.0),
                // The larger of the room below the anchor and the room
                // above it - exactly what the popup will be given, on the
                // side `popup_rect` then picks for the height it reports -
                // so a tall menu scrolls only when the window itself is
                // too short to hold it, is never cut, and a context menu
                // opened low in the page is shown whole above the pointer.
                "max_height": popup_room(size.1, open.anchor, open.align).max(160.0),
                "anchor_width": anchor_width,
            }),
        );
    }

    /// The popup document finished loading: deliver a popup that was
    /// requested before it was ready.
    pub fn overlay_ready(&mut self) {
        if self
            .overlay_open
            .as_ref()
            .map(|o| !o.shown)
            .unwrap_or(false)
        {
            self.send_overlay_show();
        }
    }

    /// The popup reported the size it needs: place and reveal it.
    pub fn overlay_resized(&mut self, width: f64, height: f64, generation: u64) {
        let size = logical_size(&self.window);
        let Some(open) = self.overlay_open.as_mut() else {
            return;
        };
        if open.generation != generation || !width.is_finite() || !height.is_finite() {
            return;
        }
        // The header of a link preview lies exactly over its page.
        let rect = if open.kind == crate::browser::page_tools::PEEK_POPUP {
            open.anchor
        } else {
            popup_rect(
                size,
                open.anchor,
                (width.max(1.0), height.max(1.0)),
                open.align,
            )
        };
        let first = !open.shown;
        open.shown = true;
        if first {
            tracing::debug!(kind = %open.kind, width, height, "popup shown");
        }
        if let Some(overlay) = &self.overlay {
            overlay.set_bounds(rect);
            if first {
                overlay.raise();
                overlay.set_visible(true);
                // A tab's card and a selection's bar only show: the
                // keyboard stays where it is. A preview takes it in its page.
                if open.kind == crate::browser::page_tools::PEEK_POPUP {
                    self.focus_later.set(false);
                    if let Some(peek) = &self.peek {
                        peek.focus();
                    }
                } else if !keeps_keyboard_away(&open.kind) {
                    self.focus_later.set(false);
                    overlay.focus();
                }
            }
        }
    }

    /// Moves the popup of `kind`, if it is the one open, to `anchor` (the
    /// header of a link preview, as the window changes size).
    fn move_overlay_anchor(&mut self, kind: &str, anchor: Rect) {
        let Some(open) = self.overlay_open.as_mut() else {
            return;
        };
        if open.kind != kind {
            return;
        }
        open.anchor = anchor;
        if open.shown {
            if let Some(overlay) = &self.overlay {
                overlay.set_bounds(anchor);
            }
        }
    }

    // Send only IDs alongside the existing snapshot. Never group across
    // windows or include closed tabs in the live filters.
    fn tab_search_filters(strip: &TabStrip) -> Value {
        let mut pinned = Vec::new();
        let mut audible = Vec::new();
        let mut muted = Vec::new();
        let mut dormant = Vec::new();
        // Compare parsed host names, never titles or query strings. Parse
        // just the authority so long paths don't slow down the popup.
        let web = |tab: &Tab| {
            let tail = tab
                .url
                .strip_prefix("https://")
                .or_else(|| tab.url.strip_prefix("http://"))?;
            let end = tail.find(['/', '?', '#', '\\']).unwrap_or(tail.len());
            crate::navigation::parse_web_url(&tab.url[..tab.url.len() - tail.len() + end])
        };
        let active = strip.active().and_then(web);
        let mut same_host = Vec::new();
        for tab in strip.tabs() {
            if active
                .as_ref()
                .is_some_and(|page| web(tab).is_some_and(|url| url.host_str() == page.host_str()))
            {
                same_host.push(tab.id);
            }
            if tab.pinned {
                pinned.push(tab.id);
            }
            if tab.muted {
                muted.push(tab.id);
            }
            if tab.audible && !tab.muted {
                audible.push(tab.id);
            }
            if matches!(tab.state, TabState::Sleeping | TabState::Unloaded) {
                dormant.push(tab.id);
            }
        }
        let duplicates = strip
            .active()
            .map(|tab| strip.duplicate_ids(tab).collect::<Vec<_>>())
            .unwrap_or_default();
        let recent: Vec<_> = strip
            .mru()
            .iter()
            .rev()
            .copied()
            .filter(|&id| Some(id) != strip.active_id())
            .collect();
        if same_host.len() < 2 {
            same_host.clear();
        }
        json!({ "pinned": pinned, "audible": audible, "muted": muted, "same_host":same_host,
            "dormant": dormant, "duplicates": duplicates, "recent": recent })
    }

    pub(crate) fn tab_search_snapshot(&mut self) -> Value {
        let mut data = crate::ui::tab_popup::search(&self.strip, self.private);
        if let Some(open) = self
            .overlay_open
            .as_mut()
            .filter(|o| o.kind == "tab_search")
        {
            open.search = Some(std::sync::Arc::new(crate::history::TabSearchIndex::new(
                &self.strip,
                self.private,
            )));
            data["search_generation"] = open.generation.into();
            data["filters"] = Self::tab_search_filters(&self.strip);
        }
        data
    }

    pub(crate) fn tab_search_index(
        &self,
        generation: u64,
    ) -> Option<std::sync::Weak<crate::history::TabSearchIndex>> {
        let open = self
            .overlay_open
            .as_ref()
            .filter(|o| o.generation == generation)?;
        open.search.as_ref().map(std::sync::Arc::downgrade)
    }

    /// How many popups were asked for so far, and how the last one closed.
    pub fn overlay_history(&self) -> (u64, Option<&(String, bool, &'static str)>) {
        (self.overlay_generation, self.last_overlay_close.as_ref())
    }

    /// Has the open popup been placed and revealed?
    pub fn overlay_is_shown(&self) -> bool {
        self.overlay_open.as_ref().map(|o| o.shown).unwrap_or(false)
    }

    pub fn overlay_kind(&self) -> Option<&str> {
        self.overlay_open.as_ref().map(|o| o.kind.as_str())
    }

    /// The button the open popup hangs from, in window coordinates.
    pub fn overlay_anchor(&self) -> Option<Rect> {
        self.overlay_open.as_ref().map(|o| o.anchor)
    }

    /// The data the open popup was opened with.
    pub fn overlay_data(&self) -> Option<&Value> {
        self.overlay_open.as_ref().map(|o| &o.data)
    }

    /// Request (permission / context menu) the open popup is answering.
    pub fn overlay_request(&self) -> Option<u64> {
        self.overlay_open.as_ref().and_then(|o| o.request)
    }

    /// Shows the page context menu for a request of tab `tab`.
    pub(super) fn open_page_menu(
        &mut self,
        core: &mut Core,
        tab: TabId,
        request: u64,
        at: (f64, f64),
        menu: super::context_menu::PageMenu,
    ) {
        let top = self.chrome_height();
        let data = menu.to_overlay_json(request);
        self.page_menu = Some(PageMenuState {
            request,
            tab,
            actions: menu.actions,
            rows: menu.rows,
            opened: Instant::now(),
        });
        self.open_overlay(
            core,
            "page_menu",
            Rect::new(at.0, at.1 + top, 0.0, 0.0),
            PopupAlign::Start,
            data,
            Some(request),
        );
    }

    /// The page context menu on screen, if any.
    pub fn page_menu(&self) -> Option<&PageMenuState> {
        self.page_menu.as_ref()
    }

    /// Answers the page menu on screen the way the popup does: with an
    /// engine command (`id`) or one of the browser's own entries (`custom`).
    pub fn answer_page_menu(&mut self, core: &mut Core, id: Option<i32>, custom: Option<usize>) {
        use super::context_menu::{ContextAction, COPY_IMAGE, SAVE_IMAGE};
        let Some(menu) = self.page_menu.as_ref() else {
            return;
        };
        let request = menu.request;
        if self.overlay_request() != Some(request)
            || self.strip.active_id() != Some(menu.tab)
            || id.is_some() == custom.is_some()
            || !menu
                .rows
                .iter()
                .any(|row| row.enabled && row.id == id && row.custom == custom)
        {
            return;
        }
        // Only a stored custom action can select an image operation. In
        // particular the popup cannot supply a URL or another tab's id.
        let (engine_choice, custom) = match custom.and_then(|index| menu.actions.get(index)) {
            Some(ContextAction::SaveImage) => (Some(SAVE_IMAGE), None),
            Some(ContextAction::CopyImage) => (Some(COPY_IMAGE), None),
            _ => (id, custom),
        };
        let anchor = self.overlay_anchor();
        if let Some(view) = self.view(menu.tab) {
            #[cfg(all(windows, feature = "cef-engine"))]
            if engine_choice == Some(SAVE_IMAGE) {
                let events = core.events.clone();
                let id = view.id;
                view.answer_context_menu(
                    request,
                    engine_choice,
                    Box::new(move || {
                        let _ = events.send_event(UserEvent::Task(Box::new(move |app| {
                            if let Some(win) = app
                                .core
                                .view_windows
                                .get(&id)
                                .and_then(|owner| app.windows.get(owner))
                            {
                                if win.view_by_id(id).is_some() {
                                    win.toast("danger", "toast.image_unavailable", json!({}));
                                }
                            }
                        })));
                    }),
                );
            } else {
                view.select_context_menu_item(request, engine_choice);
            }
            #[cfg(not(all(windows, feature = "cef-engine")))]
            view.select_context_menu_item(request, engine_choice);
        }
        self.close_overlay(core, "the page menu was answered");
        match custom {
            Some(index) => self.run_page_menu_action(core, request, index, anchor),
            None => self.page_menu = None,
        }
    }

    /// Runs one of the browser's own page-menu actions. The action is looked
    /// up by index in what the host itself put into the menu, so the popup
    /// can only choose among what it was offered.
    fn run_page_menu_action(
        &mut self,
        core: &mut Core,
        request: u64,
        index: usize,
        anchor: Option<Rect>,
    ) {
        use super::context_menu::{is_web_url, ContextAction};
        let Some(state) = self
            .page_menu
            .take()
            .filter(|state| state.request == request)
        else {
            return;
        };
        let Some(action) = state.actions.into_iter().nth(index) else {
            return;
        };
        let opener = Some(state.tab).filter(|tab| self.strip.get(*tab).is_some());
        match action {
            ContextAction::OpenInNewTab(url) if is_web_url(&url) => {
                self.open_url(core, &url, Disposition::Background, opener);
            }
            ContextAction::OpenLink(url) if is_web_url(&url) => {
                self.open_url(core, &url, Disposition::Current, opener);
            }
            ContextAction::Peek(url) if is_web_url(&url) => {
                if let Some(tab) = opener {
                    self.open_peek(core, tab, &url);
                }
            }
            ContextAction::OpenInNewWindow(url) if is_web_url(&url) => {
                // From a private window, a private one: a link must not
                // leave private browsing by a click on "new window".
                core.queue(AppAction::NewWindow {
                    private: self.private,
                    urls: vec![url],
                });
            }
            ContextAction::OpenInPrivateWindow(url) if is_web_url(&url) => {
                core.queue(AppAction::NewWindow {
                    private: true,
                    urls: vec![url],
                });
            }
            ContextAction::OpenThroughProxy { url, proxy }
                if is_web_url(&url) && core.proxy_exists(proxy) =>
            {
                let at = opener.map(InsertAt::AfterOpener).unwrap_or(InsertAt::End);
                self.open_tab(core, &url, at, false, opener, &format!("proxy:{proxy}"));
            }
            ContextAction::CapturePage => self.capture_page(core),
            ContextAction::SavePdf => self.save_page_pdf(core),
            ContextAction::ReaderView => self.run_command(core, super::Command::ReaderMode),
            ContextAction::CopyUrl(url) if is_web_url(&url) => {
                #[cfg(all(windows, feature = "cef-engine"))]
                if !crate::webview::host::try_copy_text(&url) {
                    self.toast("danger", "error.clipboard_failed", json!({}));
                }
                #[cfg(not(all(windows, feature = "cef-engine")))]
                crate::webview::host::copy_text(&url);
            }
            ContextAction::FindSelection(text) => self.open_find_with(Some(&text)),
            ContextAction::Search(query) => {
                let url = core.search_engine().search_url(&query);
                let at = opener.map(InsertAt::AfterOpener).unwrap_or(InsertAt::End);
                let context = self.context_of(opener);
                self.open_tab(core, &url, at, true, opener, &context);
            }
            ContextAction::TranslateSelection(text) => {
                if let (Some(tab), Some(anchor)) = (opener, anchor) {
                    if self.strip.active_id() == Some(tab) {
                        self.open_overlay(
                            core,
                            "selection_translation",
                            anchor,
                            PopupAlign::Start,
                            json!({ "tab": tab, "text": text }),
                            None,
                        );
                    }
                }
            }
            _ => {}
        }
    }

    /// Hides the popup. Returns what was open.
    pub fn close_overlay(
        &mut self,
        core: &mut Core,
        why: &'static str,
    ) -> Option<(String, Option<u64>)> {
        self.close_overlay_and(core, why, true)
    }

    /// Hides the popup without handing the focus back to the page: what
    /// replaces it takes the focus.
    pub fn hide_overlay(&mut self, core: &mut Core, why: &'static str) {
        let _ = self.close_overlay_and(core, why, false);
    }

    fn close_overlay_and(
        &mut self,
        _core: &mut Core,
        why: &'static str,
        refocus: bool,
    ) -> Option<(String, Option<u64>)> {
        let open = self.overlay_open.take()?;
        tracing::debug!(kind = %open.kind, shown = open.shown, why, "popup closed");
        self.last_overlay_close = Some((open.kind.clone(), open.shown, why));
        if open.kind == "page_menu" {
            // The engine is waiting for the menu's outcome. If it was already
            // answered this does nothing; otherwise the menu was dismissed.
            if let (Some(request), Some(menu)) = (open.request, self.page_menu.as_ref()) {
                if let Some(view) = self.views.get(&menu.tab) {
                    view.select_context_menu_item(request, None);
                }
            }
        }
        if open.kind == crate::browser::page_tools::PEEK_POPUP {
            self.peek_header_closed();
        }
        if let Some(overlay) = &self.overlay {
            overlay.set_visible(false);
        }
        self.overlay_event("overlay.hide", &json!({}));
        // A tab's card and a selection's bar never had the keyboard to give
        // back.
        if open.shown && refocus && !keeps_keyboard_away(&open.kind) {
            if let Some(view) = self.active_view() {
                view.focus();
            }
        }
        self.dirty = true;
        Some((open.kind, open.request))
    }

    /// Asks the toolbar to open one of its popups (keyboard shortcuts).
    pub fn request_popup(&self, kind: &str) {
        self.chrome_event("ui.popup", &json!({ "kind": kind }));
    }

    // ------------------------------------------------------------ fullscreen --

    pub fn set_fullscreen(&mut self, on: bool) {
        if self.fullscreen == on {
            return;
        }
        self.fullscreen = on;
        self.apply_fullscreen();
    }

    pub fn set_page_fullscreen(&mut self, on: bool) {
        if self.page_fullscreen == on {
            return;
        }
        self.page_fullscreen = on;
        self.apply_fullscreen();
    }

    fn apply_fullscreen(&mut self) {
        let on = self.fullscreen || self.page_fullscreen;
        if on {
            // Its button is gone with the toolbar.
            self.close_extension_popup("the window went full screen", false);
        }
        let is_on = self.window.fullscreen().is_some();
        if on != is_on {
            self.window
                .set_fullscreen(on.then_some(tao::window::Fullscreen::Borderless(None)));
        }
        self.layout();
        self.dirty = true;
    }

    // ----------------------------------------------------------------- misc --

    /// Current placement for the session file.
    pub fn placement(&self) -> Option<WindowPlacement> {
        let position = self.window.outer_position().ok()?;
        let size = self.window.inner_size();
        Some(WindowPlacement {
            x: position.x,
            y: position.y,
            width: size.width,
            height: size.height,
            maximized: self.window.is_maximized(),
        })
    }

    pub fn session_snapshot(&self) -> SessionWindow {
        crate::tabs::session::snapshot_window(&self.strip, self.placement())
    }

    /// Removes a detached WebView once its downloads are done.
    pub fn release_detached(&mut self, view: ViewId) {
        if let Some(detached) = self.detached.get(&view) {
            if !view_has_downloads(detached) {
                self.detached.remove(&view);
            }
        }
        if self
            .detached_extension_popups
            .get(&view)
            .is_some_and(|popup| !popup.has_active_downloads())
        {
            self.detached_extension_popups.remove(&view);
        }
    }

    /// Removes a detached WebView outright, whether or not it still claims
    /// to have downloads running - for when its process has already
    /// failed, so nothing will ever clear that claim the way a real
    /// `Finished` event would.
    pub fn drop_detached(&mut self, view: ViewId) {
        self.detached.remove(&view);
        self.detached_extension_popups.remove(&view);
    }

    pub fn detached_view(&self, view: ViewId) -> Option<&ContentView> {
        self.detached.get(&view)
    }

    /// Finds the view that owns a download.
    pub fn view_by_id(&self, view: ViewId) -> Option<&ContentView> {
        self.view_tabs
            .get(&view)
            .and_then(|tab| self.views.get(tab))
            .or_else(|| self.detached.get(&view))
    }

    pub fn has_active_downloads(&self) -> bool {
        self.views.values().any(view_has_downloads)
            || self.detached.values().any(view_has_downloads)
            || self
                .extension_popup_view()
                .is_some_and(ExtensionPopupView::has_active_downloads)
            || self
                .detached_extension_popups
                .values()
                .any(ExtensionPopupView::has_active_downloads)
    }

    pub fn focus_content(&self) {
        self.focus_later.set(false);
        if let Some(view) = self.active_view() {
            view.focus();
        }
    }

    pub fn focus_chrome(&self) {
        // The toolbar wants the focus (address bar): a tab that was just
        // shown must not take it away a moment later.
        self.focus_later.set(false);
        self.chrome.focus();
    }

    pub fn chrome_view(&self) -> &UiView {
        &self.chrome
    }

    pub fn overlay_view(&self) -> Option<&UiView> {
        self.overlay.as_ref()
    }

    pub fn chrome_ready(&self) -> bool {
        self.chrome_token.is_some()
    }

    pub fn logical_size(&self) -> (f64, f64) {
        logical_size(&self.window)
    }

    pub fn chrome_height(&self) -> f64 {
        self.chrome_height.height
    }
}

/// Creates the toolbar WebView of a window, loading the toolbar document.
/// Used when the window opens and when the toolbar has to be built anew
/// because the engine process behind it ended (see `recovery`).
fn create_chrome_view(
    core: &mut Core,
    parent: &Parent<'_>,
    window: WindowId,
    private: bool,
    bounds: Rect,
) -> Result<UiView, String> {
    let id = core.allocate_view_id();
    let sink = core.sink(window, id);
    let document = format!("chrome.html?{}", core.ui_query(private));
    let flavor = core.flavor;
    let devtools = core.settings.devtools_enabled;
    let appearance = core.appearance();
    let context = core.default_context()?;
    create_ui_view(
        parent,
        context,
        UiSpec {
            id,
            document,
            bounds,
            visible: bounds.height > 0.0,
            flavor,
            devtools,
            appearance,
            rounded: false,
        },
        sink,
    )
    .map_err(|err| err.to_string())
}

/// Error-page code of a tab that is not loaded until the browser has been
/// restarted (see `ProxyService::route_paused`).
pub const PAUSED_CODE: &str = "proxy_restart";

/// Is loading `display_url` in a tab of `context` held back until the
/// restart? Only web pages of ordinary tabs are: the browser's own pages do
/// not touch the network, and a tab bound to a proxy has its own gateway.
/// `route_paused` alone, not `core: &Core`, so this - the sole gate against
/// silently falling back to a direct connection while mandatory proxy mode
/// is on - can be tested on its own, without the rest of Core.
fn held_back(route_paused: bool, context: &str, display_url: &str) -> bool {
    route_paused
        && context == DEFAULT_CONTEXT
        && !display_url.is_empty()
        && display_url != "about:blank"
        && internal::parse_display(display_url).is_none()
}

fn view_has_downloads(view: &ContentView) -> bool {
    view.has_active_downloads()
}

/// Is the page at `url` protected by the content filter? A web page is,
/// unless blocking is off altogether or switched off for its site (the
/// switch in the shield's popup). A page of the browser's own has no site:
/// it says whether blocking is on at all.
fn page_protected(filter: &crate::privacy::FilterShared, url: &str) -> bool {
    if navigation::is_web_url(url) {
        filter.protects(&navigation::host_of(url))
    } else {
        filter.is_enabled()
    }
}

/// Whether a spare view may be prepared right now.
fn can_prepare_spare_view(
    has_spare: bool,
    preload_new_tab: bool,
    memory_short: bool,
    pending_exit_clear: bool,
) -> bool {
    !has_spare && preload_new_tab && !memory_short && !pending_exit_clear
}

/// The look asked of the window frame; `None` leaves it to the system.
#[cfg(windows)]
fn frame_theme(theme: crate::settings::Theme) -> Option<tao::window::Theme> {
    match theme {
        crate::settings::Theme::Dark => Some(tao::window::Theme::Dark),
        crate::settings::Theme::Light => Some(tao::window::Theme::Light),
        crate::settings::Theme::System => None,
    }
}

fn logical_size(window: &Window) -> (f64, f64) {
    let size = window.inner_size().to_logical::<f64>(window.scale_factor());
    (size.width, size.height)
}

/// Is the window's top-left area on some monitor?
fn position_is_visible(window: &Window) -> bool {
    let Ok(position) = window.outer_position() else {
        return true;
    };
    window.available_monitors().any(|monitor| {
        let origin = monitor.position();
        let size = monitor.size();
        position.x + 100 > origin.x
            && position.x < origin.x + size.width as i32 - 100
            && position.y + 20 > origin.y
            && position.y < origin.y + size.height as i32 - 100
    })
}

// A renderer can deliver the previous document's probe after the same
// view started a new one. The timestamp is for the timeout, not a document
// identity, and two probes may start in the same clock tick.
fn finish_document_input_check(
    tab: &mut Tab,
    document: u64,
    current_document: u64,
    since_ms: i64,
    now_ms: i64,
    holds_input: bool,
) -> bool {
    document == current_document
        && lifecycle::finish_input_check(tab, since_ms, now_ms, holds_input)
}

fn append_ui_query(url: &mut String, query: &str) {
    if query.is_empty() {
        return;
    }
    url.push('&');
    url.push_str(query);
}

fn window_title(tab_title: &str) -> std::borrow::Cow<'static, str> {
    if tab_title.is_empty() {
        std::borrow::Cow::Borrowed(crate::PRODUCT_NAME)
    } else {
        std::borrow::Cow::Owned(format!("{tab_title} - {}", crate::PRODUCT_NAME))
    }
}

#[cfg(test)]
mod tests {
    use super::{
        finish_document_input_check, held_back, page_protected, toolbar_wants_state, ChromeHeight,
    };
    use crate::{
        privacy::FilterShared,
        tabs::{InputCheck, InsertAt, Tab, TabStrip, DEFAULT_CONTEXT},
    };

    #[test]
    fn same_host_search_ignores_path_mentions_and_subdomains() {
        let mut strip = TabStrip::new();
        for (id, url) in [
            (1, "https://example.org/a"),
            (2, "http://example.org:8080"),
            (3, "https://evil.org/?next=https://example.org/"),
            (4, "https://other.example.org/"),
            (5, "https://example.org@evil.org/"),
            (6, "velocity://history"),
            (7, "https://example.org\\evil.org/"),
        ] {
            strip.insert(Tab::new(id, url), InsertAt::End, false);
        }
        strip.activate(1);
        assert_eq!(
            super::BrowserWindow::tab_search_filters(&strip)["same_host"],
            serde_json::json!([1, 2, 7])
        );
        strip.activate(6);
        assert_eq!(
            super::BrowserWindow::tab_search_filters(&strip)["same_host"],
            serde_json::json!([])
        );
    }

    #[test]
    fn search_filters_follow_window_audio_mru_and_duplicate_protection() {
        let mut strip = TabStrip::new();
        for id in 1..=6 {
            let mut tab = Tab::new(id, "https://example.org/shared");
            tab.state = crate::tabs::TabState::Live;
            tab.audible = matches!(id, 2 | 3);
            tab.muted = id == 3;
            if id == 4 {
                tab.context = "other".into();
            }
            if id == 5 {
                tab.input_check = InputCheck::Unsaved;
            }
            strip.insert(tab, InsertAt::End, true);
        }
        strip.set_pinned(1, true);
        strip.activate(1);
        let filters = super::BrowserWindow::tab_search_filters(&strip);
        assert_eq!(filters["pinned"], serde_json::json!([1]));
        assert_eq!(filters["audible"], serde_json::json!([2]));
        assert_eq!(filters["muted"], serde_json::json!([3]));
        assert_eq!(filters["duplicates"], serde_json::json!([6]));
        assert_eq!(filters["recent"][0], 6);
        assert!(!filters.to_string().contains("example.org"));
    }

    #[test]
    fn old_document_reply_cannot_unload_one_of_many_background_tabs() {
        let mut strip = TabStrip::new();
        for id in 1..=128 {
            strip.insert(
                Tab::new(id, format!("https://example.invalid/{id}")),
                InsertAt::End,
                id == 1,
            );
        }
        let pending = InputCheck::Pending { since_ms: 500 };
        strip.get_mut(120).unwrap().input_check = pending;
        strip.get_mut(121).unwrap().input_check = pending;

        let tab = strip.get_mut(120).unwrap();
        assert!(!finish_document_input_check(tab, 3, 4, 500, 501, false));
        assert_eq!(tab.input_check, pending);
        assert!(finish_document_input_check(tab, 4, 4, 500, 501, false));
        assert_eq!(tab.input_check, InputCheck::Clean);
        assert_eq!(strip.get(121).unwrap().input_check, pending);
        assert_eq!(strip.active_id(), Some(1));
    }

    #[test]
    fn held_back_only_holds_a_web_url_in_the_default_context_while_paused() {
        // Not paused: never held back, whatever the context or URL.
        assert!(!held_back(false, DEFAULT_CONTEXT, "https://example.com/"));
        // Paused, but a proxied tab has its own gateway - exempt.
        assert!(!held_back(true, "proxy:7", "https://example.com/"));
        // Paused, default context, an ordinary web URL: held back.
        assert!(held_back(true, DEFAULT_CONTEXT, "https://example.com/"));
    }

    #[test]
    fn held_back_exempts_internal_and_empty_urls_even_while_paused() {
        assert!(!held_back(true, DEFAULT_CONTEXT, ""));
        assert!(!held_back(true, DEFAULT_CONTEXT, "about:blank"));
        assert!(!held_back(true, DEFAULT_CONTEXT, "velocity://newtab"));
        assert!(!held_back(true, DEFAULT_CONTEXT, "velocity://settings"));
    }

    /// The window's first guess at the toolbar's height: the comfortable
    /// toolbar without the bookmarks bar.
    fn guessed() -> ChromeHeight {
        ChromeHeight {
            height: 84.0,
            rev: 0,
        }
    }

    #[test]
    fn a_height_measured_before_any_state_counts_until_a_later_one_does() {
        // The compact toolbar without the bookmarks bar, measured before it
        // had a state, while state 1 is on its way: nothing later has been
        // followed, and the first state may leave the height as it is, so
        // this report may be all there is to hear.
        let mut toolbar = guessed();
        assert!(toolbar.take_report(72.0, 0, 1));
        assert_eq!(
            toolbar,
            ChromeHeight {
                height: 72.0,
                rev: 0
            }
        );
    }

    #[test]
    fn the_first_state_is_followed_even_after_later_ones_were_sent() {
        let mut toolbar = guessed();
        // Measured with state 1; states 2 and 3 went out meanwhile and
        // left the height alone, so nothing more is coming.
        assert!(toolbar.take_report(116.0, 1, 3));
        assert_eq!(
            toolbar,
            ChromeHeight {
                height: 116.0,
                rev: 1
            }
        );
        // The same height again moves nothing, but is noted as measured
        // with the later state.
        assert!(!toolbar.take_report(116.0, 3, 3));
        assert_eq!(toolbar.rev, 3);
    }

    #[test]
    fn a_report_older_than_the_one_followed_is_ignored() {
        let mut toolbar = guessed();
        assert!(toolbar.take_report(156.0, 5, 5));
        // Measured with state 4, read once the report for state 5 has been
        // followed: the toolbar no longer looks like that.
        assert!(!toolbar.take_report(116.0, 4, 6));
        assert_eq!(
            toolbar,
            ChromeHeight {
                height: 156.0,
                rev: 5
            }
        );
        // So is a height measured before the new document had any state.
        assert!(!toolbar.take_report(84.0, 0, 6));
        // Its first state is followed.
        assert!(toolbar.take_report(116.0, 6, 6));
        assert_eq!(
            toolbar,
            ChromeHeight {
                height: 116.0,
                rev: 6
            }
        );
    }

    #[test]
    fn a_report_counts_for_no_state_that_was_never_sent_and_stays_in_bounds() {
        let mut toolbar = guessed();
        assert!(toolbar.take_report(5000.0, 9, 2));
        assert_eq!(toolbar.rev, 2);
        assert_eq!(toolbar.height, super::super::layout::CHROME_MAX_HEIGHT);
        // Half a pixel is not worth moving the page for.
        assert!(!toolbar.take_report(399.6, 2, 2));
        assert!(toolbar.take_report(0.0, 2, 2));
        // Non-finite heights (NaN / Inf) must never poison ChromeHeight or advance rev.
        let before = toolbar;
        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert!(!toolbar.take_report(bad, 9, 9), "{bad}");
            assert_eq!(toolbar, before);
        }
    }

    #[test]
    fn a_new_icon_for_a_site_on_the_bookmarks_bar_calls_for_a_state() {
        // Nothing else changed, and the toolbar was sent the bar of
        // revision 4; a site on the bar has a new icon, which makes it 5.
        assert!(toolbar_wants_state(false, true, Some(4), 5));
        // Once that is sent, nothing more is wanted.
        assert!(!toolbar_wants_state(false, true, Some(5), 5));
        // A hidden bar waits for the state that shows it.
        assert!(!toolbar_wants_state(false, false, Some(4), 5));
        assert!(toolbar_wants_state(true, false, Some(5), 5));
    }

    #[test]
    fn the_shield_follows_the_switch_of_the_site_in_the_tab() {
        let filter = FilterShared::default();
        assert!(page_protected(&filter, "https://www.rust-lang.org/learn"));
        // Switched off for the site (and so for its subdomains): this page
        // is not protected, another site still is.
        filter.set_site_protection("rust-lang.org", false);
        assert!(!page_protected(&filter, "https://www.rust-lang.org/learn"));
        assert!(page_protected(&filter, "https://docs.rs/"));
        // On again.
        filter.set_site_protection("rust-lang.org", true);
        assert!(page_protected(&filter, "https://www.rust-lang.org/learn"));
    }

    #[test]
    fn a_page_without_a_site_follows_the_global_switch() {
        let filter = FilterShared::default();
        filter.set_site_protection("settings", false);
        assert!(page_protected(&filter, "velocity://settings"));
        assert!(page_protected(&filter, ""));
        filter.set_enabled(false);
        assert!(!page_protected(&filter, "velocity://settings"));
        assert!(!page_protected(&filter, "https://docs.rs/"));
    }

    #[test]
    fn spare_view_is_skipped_when_memory_is_short() {
        assert!(super::can_prepare_spare_view(false, true, false, false));
        assert!(!super::can_prepare_spare_view(false, true, true, false));
        assert!(!super::can_prepare_spare_view(true, true, false, false));
        assert!(!super::can_prepare_spare_view(false, false, false, false));
        assert!(!super::can_prepare_spare_view(false, true, false, true));
    }

    #[test]
    fn window_title_borrows_product_name_when_tab_title_is_empty() {
        let empty = super::window_title("");
        assert!(matches!(empty, std::borrow::Cow::Borrowed(_)));
        assert_eq!(empty.as_ref(), crate::PRODUCT_NAME);

        let named = super::window_title("Docs");
        assert_eq!(named.as_ref(), format!("Docs - {}", crate::PRODUCT_NAME));
    }

    #[test]
    fn append_ui_query_skips_empty_query_and_appends_non_empty() {
        let mut url = "https://velocity.invalid/error?code=offline".to_string();
        super::append_ui_query(&mut url, "");
        assert_eq!(url, "https://velocity.invalid/error?code=offline");
        super::append_ui_query(&mut url, "theme=dark&lang=en");
        assert_eq!(
            url,
            "https://velocity.invalid/error?code=offline&theme=dark&lang=en"
        );
    }

    #[test]
    fn toolbar_wants_state_handles_missing_bookmarks_rev_and_large_stale_doc_check() {
        assert!(toolbar_wants_state(false, true, None, 0));
        assert!(!toolbar_wants_state(false, false, None, 5));
        assert!(!toolbar_wants_state(false, true, Some(10), 10));
        assert!(toolbar_wants_state(false, true, Some(9), 10));

        let mut tab = Tab::new(1, "https://example.invalid/doc");
        tab.input_check = InputCheck::Pending { since_ms: 100 };
        assert!(!finish_document_input_check(
            &mut tab, 0, 1, 100, 101, false
        ));
        assert_eq!(tab.input_check, InputCheck::Pending { since_ms: 100 });
        assert!(!finish_document_input_check(&mut tab, 1, 1, 100, 101, true));
        assert_eq!(tab.input_check, InputCheck::Unsaved);
    }
}
