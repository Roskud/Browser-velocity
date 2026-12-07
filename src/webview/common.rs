//! What the browser's views are made with and report, whatever the engine:
//! shared by the WebView2 views (`host.rs`) and the CEF views
//! (`host_cef.rs`).

use std::{
    cell::{Cell, RefCell},
    path::PathBuf,
    rc::Rc,
};

use super::events::{ViewEvent, ViewId};
use crate::{
    browser::layout::Rect,
    navigation::internal::UrlFlavor,
    security::{
        attribution::{Attribution, NavKind, Verdict},
        url_policy::{decide_navigation, NavContext, NavDecision},
    },
};

/// Graphite background painted before a document renders (no white flash).
pub const BACKGROUND: (u8, u8, u8, u8) = (12, 13, 17, 255);
/// The same for the light theme (no dark flash): `--bg-0` of the light theme
/// in `ui/css/tokens.css`.
pub const LIGHT_BACKGROUND: (u8, u8, u8, u8) = (232, 234, 240, 255);

/// Matches `--radius-m` in `ui/css/tokens.css`: the corner radius the
/// overlay's own page draws its popup box with. Windows clips the window
/// itself to the same curve (`win::round_window_corners`), so the plain
/// rectangle WebView2 otherwise gives it does not show a sharp corner past
/// the page's own rounded border.
#[cfg_attr(not(windows), allow(dead_code))]
pub const POPUP_RADIUS_DIP: f64 = 10.0;

/// A CSS radius, in the document's own DPI-independent pixels, as the
/// physical pixels a window-clipping API needs at `dpi` (96 = 100%).
#[cfg_attr(not(windows), allow(dead_code))]
pub fn physical_radius_px(radius_dip: f64, dpi: u32) -> i32 {
    (radius_dip * dpi as f64 / 96.0).round().max(0.0) as i32
}

/// How windows and views are to look around what they show.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Appearance {
    /// What the user chose. It is also the color scheme asked of the engine,
    /// which pages see as `prefers-color-scheme`; "system" leaves that to
    /// the operating system.
    pub theme: crate::settings::Theme,
    /// Whether that comes out dark at the moment: for "system", what the
    /// operating system says.
    pub dark: bool,
}

impl Appearance {
    /// The color painted until a document has rendered.
    pub fn background(self) -> (u8, u8, u8, u8) {
        if self.dark {
            BACKGROUND
        } else {
            LIGHT_BACKGROUND
        }
    }
}

/// Where WebViews are embedded.
pub struct Parent<'a> {
    pub window: &'a tao::window::Window,
    #[cfg(not(windows))]
    pub fixed: &'a gtk::Fixed,
}

/// Delivers a WebView's events to the browser.
#[derive(Clone)]
pub struct ViewSink(Rc<dyn Fn(ViewEvent)>);

impl ViewSink {
    pub fn new(deliver: impl Fn(ViewEvent) + 'static) -> ViewSink {
        ViewSink(Rc::new(deliver))
    }

    pub fn send(&self, event: ViewEvent) {
        (self.0)(event)
    }
}

/// The extensions the engine of a context should have (see
/// `crate::extensions`), and who to tell what it made of them.
pub struct ExtensionPlan {
    pub wanted: Vec<crate::extensions::store::Wanted>,
    /// Called once, from inside the engine's message handling: it must only
    /// pass the report on.
    pub done: Box<dyn FnOnce(crate::extensions::EngineReport)>,
}

/// What an engine is told when a plan is carried out: worked out from the
/// engine's record (see `crate::extensions::store::read_synced`) at that
/// moment, not when the plan was left - only one plan is with the engine at
/// a time, so the record then says what the earlier ones did.
#[cfg_attr(not(windows), allow(dead_code))]
pub struct ExtensionOrder {
    pub wanted: Vec<crate::extensions::store::Wanted>,
    /// Identifiers to install again although the engine has them: their
    /// files are new.
    pub renew: Vec<String>,
    /// What the browser gave this engine before: the only extensions taken
    /// away from it when they are not wanted. The engine lists extensions of
    /// its own as well, and those are not the browser's to remove.
    pub given_before: Vec<String>,
    pub done: Box<dyn FnOnce(crate::extensions::EngineReport)>,
}

/// Keeps WebRTC to the proxy in the documents of a guarded context (see
/// `webrtc_guard.js`).
pub const WEBRTC_GUARD: &str = include_str!("webrtc_guard.js");

pub struct UiSpec {
    pub id: ViewId,
    /// Document inside the UI bundle with its query, e.g. `chrome.html?theme=dark`.
    pub document: String,
    pub bounds: Rect,
    pub visible: bool,
    pub flavor: UrlFlavor,
    pub devtools: bool,
    pub appearance: Appearance,
    /// Whether the window is to be clipped to `POPUP_RADIUS_DIP`'s rounded
    /// corners - a floating popup wants this; the toolbar, square itself
    /// and as wide as the window, does not.
    pub rounded: bool,
}

/// Kinds of engine-held browsing data that can be cleared.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Deserialize)]
#[serde(default)]
pub struct DataKinds {
    pub cookies: bool,
    pub cache: bool,
    /// Local storage, IndexedDB, service workers and the like.
    pub site_storage: bool,
    pub saved_passwords: bool,
    pub autofill: bool,
}

impl DataKinds {
    pub fn any(&self) -> bool {
        self.cookies || self.cache || self.site_storage || self.saved_passwords || self.autofill
    }
}

/// What an extension's window is made with.
pub struct ExtensionPopupSpec {
    pub id: ViewId,
    /// The page the extension's manifest names for its toolbar button.
    pub url: String,
    pub bounds: Rect,
    /// Its color scheme, which pages are offered (on Windows).
    #[cfg_attr(not(windows), allow(dead_code))]
    pub appearance: Appearance,
    pub devtools: bool,
    /// What the user chose for forms, as in tabs.
    pub general_autofill: bool,
    #[cfg_attr(not(windows), allow(dead_code))]
    pub password_autosave: bool,
    /// Folder a file the window's own page saves (an extension's "Export",
    /// say) is saved to - the setting as it is when the window opens; a
    /// change while it is still open reaches the next one, as a popup is
    /// opened fresh every time.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub download_dir: PathBuf,
    /// Its pages get `chrome.windows` from Velocity
    /// (`crate::extensions::windows::SHIM`): only for an extension that has
    /// a bridge page open in this engine, which answers the calls.
    pub windows: bool,
}

/// What an extension's window shows behind a page that paints no background
/// of its own: white in either theme, as in Chrome's extension windows -
/// such pages are made for that, and their text is black. (The browser's
/// graphite would leave it unreadable.) A page that declares a dark color
/// scheme gets the engine's dark canvas all the same. The window is hidden
/// until its page has been measured, so this is never seen as a flash.
pub const EXTENSION_BACKGROUND: (u8, u8, u8, u8) = (255, 255, 255, 255);

/// State shared between a content view's callbacks and its owner. Callbacks
/// run inside the message loop and must not touch browser state directly, so
/// everything they need to decide synchronously lives here.
pub struct ContentShared {
    /// Platform URL of the document currently committed in the view.
    pub current_url: RefCell<String>,
    /// URL of the main-frame navigation in flight (cleared by the commit).
    pub pending_url: RefCell<String>,
    /// Recent navigations of child frames (see the type).
    pub frame_navigations: crate::privacy::FrameNavigations,
    /// The content filter.
    pub filter: std::sync::Arc<crate::privacy::FilterShared>,
    /// What the browser asked the engine to do, to tell its own navigations
    /// from a page's.
    pub(crate) attribution: Attribution,
    /// The engine's number of the navigation that started last (0: unknown).
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(crate) latest_navigation: Cell<u64>,
    /// The navigation whose content the engine began to show last, and
    /// whether that content is the engine's own error page.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(crate) shown_content: Cell<(u64, bool)>,
    /// Is the policy for launching external applications in place? Links to
    /// other programs are let through to the engine only if it is.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(crate) external_policy: Cell<bool>,
    /// When the browser last asked the engine to give this view the focus,
    /// if the engine has not reported the focus since.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(crate) focus_requested: Cell<Option<std::time::Instant>>,
    pub file_urls_enabled: Cell<bool>,
    /// Messages dropped because they came from a document that is not an
    /// internal page.
    pub rejected_messages: Cell<u64>,
    /// Navigations refused by the policy.
    pub denied_navigations: Cell<u64>,
    /// Folder new downloads are saved to. Reference-counted so that
    /// `attach_downloads` can be given just this cell - live, so a change
    /// of setting still reaches it - instead of the whole `ContentShared`,
    /// which carries navigation-attribution and filter state a download
    /// has no business touching.
    pub download_dir: Rc<RefCell<PathBuf>>,
    /// Ask where to save each download (the "Ask where to save" setting);
    /// live for the same reason as `download_dir`.
    pub ask_download_location: Rc<Cell<bool>>,
    /// Downloads in progress (development shell bookkeeping).
    pub active_downloads: Cell<u32>,
    pub flavor: UrlFlavor,
}

impl ContentShared {
    /// The navigation policy, applied when the engine announces a top-level
    /// navigation. Returns whether it may proceed.
    pub(crate) fn on_navigation(&self, sink: &ViewSink, target: String) -> bool {
        match self.attribution.begin(&target) {
            Verdict::Decide { browser_initiated } => self.decide(sink, target, browser_initiated),
            // The engine tells how this navigation came about, but only to
            // the handler that runs right after this one. `confirm` finishes
            // the decision there, and the navigation is cancelled if need be.
            Verdict::AwaitKind => true,
        }
    }

    /// Finishes the decision `on_navigation` left open, now that the engine
    /// has told how the navigation came about. Returns whether the navigation
    /// may proceed (true as well when nothing was left open).
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(crate) fn confirm(
        &self,
        sink: &ViewSink,
        target: &str,
        kind: NavKind,
        redirected: bool,
    ) -> bool {
        match self.attribution.confirm(target, kind, redirected) {
            Some((target, browser_initiated)) => self.decide(sink, target, browser_initiated),
            None => true,
        }
    }

    fn decide(&self, sink: &ViewSink, target: String, browser_initiated: bool) -> bool {
        let current = self.current_url.borrow().clone();
        let decision = decide_navigation(
            &target,
            &NavContext {
                current_url: &current,
                browser_initiated,
                file_urls_enabled: self.file_urls_enabled.get(),
                flavor: self.flavor,
            },
        );
        match decision {
            NavDecision::Allow => {
                // The content filter must recognize the page the user is
                // going to, so it never blocks it.
                *self.pending_url.borrow_mut() = target.clone();
                self.frame_navigations.clear();
                sink.send(ViewEvent::NavStarting { url: target });
                true
            }
            // WebView2 runs its external-protocol flow next, where the
            // launch policy (and the engine's own confirmation) applies -
            // provided the policy could be attached. On a runtime too old
            // for that, such links go nowhere.
            NavDecision::External => {
                // The navigation ends as "aborted" whatever becomes of the
                // launch; the browser is told first, so that it keeps the
                // tab's page instead of showing an error for it.
                sink.send(ViewEvent::ExternalStarting { url: target });
                cfg!(windows) && self.external_policy.get()
            }
            NavDecision::Deny(_) => {
                self.denied_navigations
                    .set(self.denied_navigations.get() + 1);
                sink.send(ViewEvent::NavigationDenied { url: target });
                false
            }
        }
    }
}

#[derive(Clone, Debug)]
pub struct ContentSettings {
    pub devtools: bool,
    pub file_urls: bool,
    pub general_autofill: bool,
    pub password_autosave: bool,
    pub appearance: Appearance,
    pub download_dir: PathBuf,
    /// Ask for a file name and folder before each download is saved.
    pub ask_download_location: bool,
    pub block_notification_requests: bool,
    /// The content filter shared by every view of the profile.
    pub filter: std::sync::Arc<crate::privacy::FilterShared>,
    /// The engine's own tracking prevention level.
    pub tracking: crate::settings::TrackingLevel,
    /// Web pages get the password page script (`passwords::assist`): saved
    /// passwords may be offered to them, or what they sign in with saved.
    pub password_assist: bool,
}

pub struct ContentSpec {
    pub id: ViewId,
    /// Platform URL to load first (a browser-initiated navigation).
    pub url: Option<String>,
    pub bounds: Rect,
    pub visible: bool,
    pub private: bool,
    pub flavor: UrlFlavor,
    pub settings: ContentSettings,
}

/// Counts a tab view in its network context for as long as the view exists.
pub(crate) struct LiveView(Rc<Cell<usize>>);

impl LiveView {
    pub(crate) fn new(counter: &Rc<Cell<usize>>) -> LiveView {
        counter.set(counter.get() + 1);
        LiveView(counter.clone())
    }
}

impl Drop for LiveView {
    fn drop(&mut self) {
        self.0.set(self.0.get().saturating_sub(1));
    }
}

/// A cookie as the engine keeps it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredCookie {
    pub name: String,
    pub value: String,
    /// With a leading dot for a cookie of the domain and its subdomains.
    pub domain: String,
    pub path: String,
    pub expires_unix_s: Option<i64>,
    pub is_session: bool,
    pub secure: bool,
    pub http_only: bool,
    pub same_site: crate::migration::SameSite,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DownloadAction {
    Pause,
    Resume,
    Cancel,
    /// Shows the engine's own downloads window, where a download it holds
    /// for the user's decision (a program, by SmartScreen) is kept or
    /// discarded.
    Review,
}
