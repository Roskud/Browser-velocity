//! Creation and control of WebViews, whatever engine shows them.
//!
//! Three kinds of view exist:
//!
//! * **UI views** show the trusted browser UI (`velocity-ui` bundle). They can
//!   never navigate anywhere else.
//! * **Content views** show tabs: web pages and the `velocity://` pages. Their
//!   navigations are checked against the navigation policy, and messages from
//!   documents that are not internal pages are dropped before they reach the
//!   browser.
//! * **Extension windows** show the page an extension's toolbar button opens.
//!
//! The browser holds [`UiView`], [`ContentView`] and [`ExtensionPopupView`]:
//! what is the same for every engine - the state shared with a tab's
//! callbacks, the navigation policy's bookkeeping, the count of a context's
//! views - lives in them. What an engine does is behind the traits
//! [`UiBackend`], [`ContentBackend`] and [`PopupBackend`], made by a
//! [`Backend`]. WebView2 (and WebKitGTK in the Linux development shell),
//! through wry, is the backend of [`wry`]; another engine (Servo, in
//! `engines/velocity-servo`) installs its own with [`set_backend`] before
//! the browser starts. An engine that cannot do something answers so
//! (`false`, `None`, an error) and never pretends.

pub mod wry;

use std::{
    cell::{Cell, RefCell},
    path::PathBuf,
    rc::Rc,
};

use super::{
    engine::Engine,
    events::{ViewEvent, ViewId},
};
use crate::{
    browser::layout::Rect,
    navigation::{
        internal::{UrlFlavor, UI_PROTOCOL},
        is_web_url,
    },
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
pub(crate) const POPUP_RADIUS_DIP: f64 = 10.0;

/// A CSS radius, in the document's own DPI-independent pixels, as the
/// physical pixels a window-clipping API needs at `dpi` (96 = 100%).
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn physical_radius_px(radius_dip: f64, dpi: u32) -> i32 {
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

#[derive(Debug, thiserror::Error)]
pub enum HostError {
    #[error("WebView error: {0}")]
    Wry(#[from] ::wry::Error),
    #[error("{0}")]
    Platform(String),
}

pub type Result<T> = std::result::Result<T, HostError>;

/// A cookie as the engines hand them to the browser.
pub use ::wry::cookie::Cookie;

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

// ---------------------------------------------------------------------------
// The engine behind the views
// ---------------------------------------------------------------------------

/// A web engine, as the views are made with it. One for the whole program:
/// [`set_backend`] chooses it before the browser starts; otherwise it is the
/// engine of [`wry`].
pub trait Backend {
    /// Which engine this is.
    fn engine(&self) -> Engine;
    /// Its version, if it can be told.
    fn version(&self) -> Option<String>;
    fn create_ui_view(
        &self,
        parent: &Parent<'_>,
        context: &mut NetContext,
        spec: &UiSpec,
        sink: ViewSink,
    ) -> Result<Box<dyn UiBackend>>;
    /// An extension's window, for a page of `extension`.
    fn create_extension_popup_view(
        &self,
        parent: &Parent<'_>,
        context: &mut NetContext,
        spec: &ExtensionPopupSpec,
        extension: &str,
        sink: ViewSink,
    ) -> Result<Box<dyn PopupBackend>>;
    /// A tab's view. `shared` is the state its callbacks share with the
    /// browser: the engine's navigation handler decides with
    /// [`ContentShared::on_navigation`], and its messages are kept to what
    /// [`ContentShared::accept_message`] lets through.
    fn create_content_view(
        &self,
        parent: &Parent<'_>,
        context: &mut NetContext,
        spec: &ContentSpec,
        shared: Rc<ContentShared>,
        sink: ViewSink,
    ) -> Result<Box<dyn ContentBackend>>;
    /// Roles of the engine processes of `context`, when the engine reports them.
    fn process_kinds(&self, context: &NetContext) -> Vec<(u32, String)>;
    /// Has a view been created in `context` yet (is its engine started)?
    fn is_started(&self, context: &NetContext) -> bool;

    /// How the addresses of the browser's own documents look with this
    /// engine: under schemes of their own where the engine gives such a
    /// scheme an origin (WebView2), as `https://<scheme>.localhost` where
    /// it does not (Servo: a scheme it does not know has an opaque origin,
    /// on which a document's own files are not its own).
    fn url_flavor(&self) -> UrlFlavor {
        UrlFlavor::current()
    }

    /// The program's event loop runs: `wake`, callable from any thread,
    /// has it call [`Backend::spin`] soon. An engine whose work arrives on
    /// threads of its own asks for its turn on the UI thread with it.
    fn start(&self, wake: std::sync::Arc<dyn Fn() + Send + Sync>) {
        let _ = wake;
    }
    /// The engine's turn on the UI thread: it does what has become due.
    fn spin(&self) {}
    /// The last private window is closed: what private browsing left in
    /// the engine (cookies, storage, caches, logins) is to go, so that the
    /// next private window starts from nothing. WebView2 does this itself
    /// once its last InPrivate view is gone.
    fn forget_private(&self) {}
    /// A window of the browser got an event: the input of an engine that
    /// draws into the window itself.
    fn window_event(&self, window: tao::window::WindowId, event: &tao::event::WindowEvent<'_>) {
        let _ = (window, event);
    }
    /// The system asks for a window of the browser to be drawn again.
    fn redraw(&self, window: tao::window::WindowId) {
        let _ = window;
    }
    /// The program is ending: the engine stops, its views gone.
    fn shut_down(&self) {}
}

thread_local! {
    /// The engine of the program, on the thread that makes views (the UI
    /// thread). Views are made on that thread only.
    static BACKEND: RefCell<Option<Rc<dyn Backend>>> = const { RefCell::new(None) };
}

/// Makes `backend` the engine of every view made from now on. Called once,
/// before the browser starts, by a program built on another engine.
pub fn set_backend(backend: Rc<dyn Backend>) {
    BACKEND.with(|cell| *cell.borrow_mut() = Some(backend));
}

/// The engine views are made with.
pub fn backend() -> Rc<dyn Backend> {
    BACKEND.with(|cell| {
        cell.borrow_mut()
            .get_or_insert_with(|| Rc::new(wry::WryBackend))
            .clone()
    })
}

/// A network context: one engine profile (on Windows a WebView2 environment,
/// a browser process group) with its own user data folder and browser
/// arguments. Tabs with different proxy settings live in different contexts.
pub struct NetContext {
    pub name: String,
    pub data_dir: PathBuf,
    pub browser_args: String,
    /// Loopback port of the Velocity gateway serving this context, if any.
    pub gateway_port: Option<u16>,
    /// How the context reaches the network, as its engine was told.
    pub network: crate::webview::args::NetworkMode,
    /// Number of tab views that currently live in this context.
    live: Rc<Cell<usize>>,
    /// The engine of this context is started with extensions allowed.
    pub extensions: bool,
    /// WebRTC must not send UDP around the proxy here: every document of
    /// the context gets [`WEBRTC_GUARD`], since WebView2 does not honour the
    /// engine's switch for that policy.
    pub webrtc_guarded: bool,
    /// What the engine should run for extensions, waiting for a view of
    /// this context through which it can be told.
    extension_plan: Option<ExtensionPlan>,
    /// When the engine was last told a plan it has not answered yet. One
    /// plan at a time: each is worked out from what the engine has at that
    /// moment, and two at once would each see what the other is changing.
    extension_plan_told: Rc<Cell<Option<std::time::Instant>>>,
    /// The engine this context's views are made with.
    backend: Rc<dyn Backend>,
    /// What wry's engine keeps of the context (see [`wry`]).
    wry: wry::WryContext,
    /// What another engine keeps of the context: its own to set and read.
    pub engine_state: Option<Box<dyn std::any::Any>>,
}

impl NetContext {
    pub fn new(
        name: &str,
        data_dir: PathBuf,
        browser_args: String,
        network: crate::webview::args::NetworkMode,
        extensions: bool,
    ) -> NetContext {
        let gateway_port = match network {
            crate::webview::args::NetworkMode::Gateway { port } => Some(port),
            _ => None,
        };
        let backend = backend();
        let wry = wry::WryContext::new();
        NetContext {
            extensions,
            webrtc_guarded: false,
            extension_plan: None,
            extension_plan_told: Rc::new(Cell::new(None)),
            name: name.to_string(),
            data_dir,
            browser_args,
            gateway_port,
            network,
            live: Rc::new(Cell::new(0)),
            backend,
            wry,
            engine_state: None,
        }
    }

    /// How many tab views live in this context right now. While it is not
    /// zero the context's data folder is in use by the web engine.
    pub fn live_views(&self) -> usize {
        self.live.get()
    }

    /// Roles of this context's engine processes, when the engine reports them.
    pub fn process_kinds(&self) -> Vec<(u32, String)> {
        self.backend.process_kinds(self)
    }

    /// Has a WebView been created in this context yet?
    pub fn is_started(&self) -> bool {
        self.backend.is_started(self)
    }

    /// Leaves a plan for the engine of this context. It is carried out
    /// through the next view created in the context, or through one that is
    /// there ([`ContentView::apply_extension_plan`]) - after the plan the
    /// engine is busy with, if it is busy with one; a plan left before that
    /// replaces the one before it, which is told so.
    pub fn plan_extensions(&mut self, plan: ExtensionPlan) {
        if let Some(previous) = self.extension_plan.replace(plan) {
            (previous.done)(crate::extensions::EngineReport {
                unavailable: Some("replaced by a newer plan".into()),
                ..Default::default()
            });
        }
    }

    /// The plan waiting for the engine, taken: for an engine that carries
    /// out plans of its own way, or answers that it cannot.
    pub fn take_extension_plan(&mut self) -> Option<ExtensionPlan> {
        self.extension_plan.take()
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
pub const WEBRTC_GUARD: &str = include_str!("../webrtc_guard.js");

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

/// Counts a tab view in its network context for as long as the view exists.
struct LiveView(Rc<Cell<usize>>);

impl LiveView {
    fn new(counter: &Rc<Cell<usize>>) -> LiveView {
        counter.set(counter.get() + 1);
        LiveView(counter.clone())
    }
}

impl Drop for LiveView {
    fn drop(&mut self) {
        self.0.set(self.0.get().saturating_sub(1));
    }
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

/// A callback given a result once.
pub type Done<T> = Box<dyn FnOnce(std::result::Result<T, String>)>;

// ---------------------------------------------------------------------------
// UI views
// ---------------------------------------------------------------------------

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

/// What an engine does for a UI view.
pub trait UiBackend {
    /// Clears browsing data of the profile the view belongs to; `done` runs
    /// on the UI thread, possibly before this returns.
    fn clear_browsing_data(&self, kinds: DataKinds, done: Done<()>);
    /// The same, waiting for it at most `timeout`.
    fn clear_browsing_data_blocking(&self, kinds: DataKinds, timeout: std::time::Duration);
    fn eval(&self, script: &str);
    /// Runs `script` and hands its result, as JSON, to `done`; false when
    /// the script could not be handed to the engine (`done` never runs).
    fn eval_with_result(&self, script: &str, done: Box<dyn Fn(String) + Send>) -> bool;
    /// Tells the engine of `context` (which the view lives in) the plan
    /// that waits there.
    fn apply_extension_plan(&self, context: &mut NetContext);
    /// Loads `url` in place of the document shown.
    fn load_url(&self, url: &str);
    fn set_appearance(&self, appearance: Appearance);
    fn set_bounds(&self, bounds: Rect);
    fn set_visible(&self, visible: bool);
    fn focus(&self);
    fn raise(&self);
    fn open_devtools(&self);
    fn url(&self) -> String;
    /// Outer rectangle of the view and the parent's client size, in
    /// physical pixels.
    #[cfg(windows)]
    fn geometry(&self, parent: windows::Win32::Foundation::HWND) -> Option<super::win::Geometry>;
    /// Whether the view is shown (its window is visible).
    #[cfg(windows)]
    fn is_shown(&self) -> bool;
}

/// A WebView showing the trusted browser UI.
pub struct UiView {
    pub id: ViewId,
    inner: Box<dyn UiBackend>,
}

pub fn create_ui_view(
    parent: &Parent<'_>,
    context: &mut NetContext,
    spec: UiSpec,
    sink: ViewSink,
) -> Result<UiView> {
    let backend = context.backend.clone();
    let inner = backend.create_ui_view(parent, context, &spec, sink)?;
    Ok(UiView { id: spec.id, inner })
}

impl UiView {
    /// Clears browsing data of the profile this view belongs to (the same
    /// profile as the tabs of the default network context). `done` runs on
    /// the UI thread.
    pub fn clear_browsing_data(
        &self,
        kinds: DataKinds,
        done: impl FnOnce(std::result::Result<(), String>) + 'static,
    ) {
        self.inner.clear_browsing_data(kinds, Box::new(done));
    }

    /// Clears data and waits for it (used while the browser is closing).
    pub fn clear_browsing_data_blocking(&self, kinds: DataKinds, timeout: std::time::Duration) {
        self.inner.clear_browsing_data_blocking(kinds, timeout);
    }

    pub fn eval(&self, script: &str) {
        self.inner.eval(script);
    }

    /// Evaluates script and passes the JSON result to `done`.
    pub fn eval_with_result(&self, script: &str, done: impl Fn(String) + Send + 'static) {
        self.inner.eval_with_result(script, Box::new(done));
    }

    /// Tells the engine of `context` (which this view lives in) the plan
    /// that waits there.
    pub fn apply_extension_plan(&self, context: &mut NetContext) {
        self.inner.apply_extension_plan(context);
    }

    /// Loads a document of the UI bundle (with its query) in place of the
    /// one shown - the same document again, as a rule, to pick up what a
    /// document reads once, when it starts: its language.
    pub fn load_document(&self, flavor: UrlFlavor, document: &str) {
        self.inner
            .load_url(&format!("{}/{document}", flavor.origin(UI_PROTOCOL)));
    }

    /// Follows a change of the theme: the background painted before a
    /// document renders, and the color scheme the engine offers to pages.
    pub fn set_appearance(&self, appearance: Appearance) {
        self.inner.set_appearance(appearance);
    }

    pub fn set_bounds(&self, bounds: Rect) {
        self.inner.set_bounds(bounds);
    }

    pub fn set_visible(&self, visible: bool) {
        self.inner.set_visible(visible);
    }

    pub fn focus(&self) {
        self.inner.focus();
    }

    /// Moves the view above its sibling WebViews.
    pub fn raise(&self) {
        self.inner.raise();
    }

    pub fn open_devtools(&self) {
        self.inner.open_devtools();
    }

    pub fn url(&self) -> String {
        self.inner.url()
    }

    /// Outer rectangle of the view (x, y, width, height) and the parent's
    /// client size, in physical pixels.
    #[cfg(windows)]
    pub fn geometry(
        &self,
        parent: windows::Win32::Foundation::HWND,
    ) -> Option<super::win::Geometry> {
        self.inner.geometry(parent)
    }

    /// Whether the view is shown (its window is visible).
    #[cfg(windows)]
    pub fn is_shown(&self) -> bool {
        self.inner.is_shown()
    }
}

// ---------------------------------------------------------------------------
// Extension windows
// ---------------------------------------------------------------------------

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

/// What an engine does for an extension's window.
pub trait PopupBackend {
    fn eval(&self, script: &str);
    /// As [`UiBackend::eval_with_result`].
    fn eval_with_result(&self, script: &str, done: Box<dyn Fn(String) + Send>) -> bool;
    fn open_devtools(&self);
    /// What the engine has of the window's settings (the self-test reads
    /// them back).
    #[cfg(windows)]
    fn engine_settings(&self) -> Option<super::win::PopupSettings>;
    /// Where the window is in its parent, in physical pixels, and whether it
    /// is the topmost of the parent's views at its middle.
    #[cfg(windows)]
    fn placement(&self, parent: windows::Win32::Foundation::HWND) -> Option<super::win::Placement>;
    fn set_bounds(&self, bounds: Rect);
    fn set_visible(&self, visible: bool);
    fn focus(&self);
    fn raise(&self);
    fn url(&self) -> String;
    #[cfg(windows)]
    fn geometry(&self, parent: windows::Win32::Foundation::HWND) -> Option<super::win::Geometry>;
    /// Pauses, resumes or cancels a download its own page started.
    fn control_download(&self, key: u64, action: DownloadAction) -> bool;
    /// Does the window's page own a download that is still running?
    fn has_active_downloads(&self) -> bool;
}

/// A WebView showing an extension's window: the page its toolbar button
/// opens, under that button. It is created hidden and shown once its page
/// has been measured; it has no bridge to the browser, and shows only pages
/// of its own extension. A site it is to show is reported (on Windows), to
/// become a tab.
pub struct ExtensionPopupView {
    pub id: ViewId,
    inner: Box<dyn PopupBackend>,
    _live: LiveView,
}

pub fn create_extension_popup_view(
    parent: &Parent<'_>,
    context: &mut NetContext,
    spec: ExtensionPopupSpec,
    sink: ViewSink,
) -> Result<ExtensionPopupView> {
    let Some(extension) = crate::extensions::id::extension_of_url(&spec.url).map(str::to_string)
    else {
        return Err(HostError::Platform("not a page of an extension".into()));
    };
    let backend = context.backend.clone();
    let inner = backend.create_extension_popup_view(parent, context, &spec, &extension, sink)?;
    Ok(ExtensionPopupView {
        id: spec.id,
        inner,
        _live: LiveView::new(&context.live),
    })
}

impl ExtensionPopupView {
    pub fn eval(&self, script: &str) {
        self.inner.eval(script);
    }

    /// Evaluates script and passes the JSON result to `done`. False when the
    /// script could not be handed to the engine (`done` is never called).
    pub fn eval_with_result(&self, script: &str, done: impl Fn(String) + Send + 'static) -> bool {
        self.inner.eval_with_result(script, Box::new(done))
    }

    /// Opens the developer tools of the window's page.
    pub fn open_devtools(&self) {
        self.inner.open_devtools();
    }

    /// What the engine has of the window's settings (the self-test reads
    /// them back).
    #[cfg(windows)]
    pub fn engine_settings(&self) -> Option<super::win::PopupSettings> {
        self.inner.engine_settings()
    }

    /// Where the window is in its parent, in physical pixels, and whether it
    /// is the topmost of the parent's views at its middle.
    #[cfg(windows)]
    pub fn placement(
        &self,
        parent: windows::Win32::Foundation::HWND,
    ) -> Option<super::win::Placement> {
        self.inner.placement(parent)
    }

    pub fn set_bounds(&self, bounds: Rect) {
        self.inner.set_bounds(bounds);
    }

    pub fn set_visible(&self, visible: bool) {
        self.inner.set_visible(visible);
    }

    pub fn focus(&self) {
        self.inner.focus();
    }

    /// Moves the view above its sibling WebViews.
    pub fn raise(&self) {
        self.inner.raise();
    }

    pub fn url(&self) -> String {
        self.inner.url()
    }

    /// Outer rectangle of the view and the parent's client size, in
    /// physical pixels.
    #[cfg(windows)]
    pub fn geometry(
        &self,
        parent: windows::Win32::Foundation::HWND,
    ) -> Option<super::win::Geometry> {
        self.inner.geometry(parent)
    }

    /// Pauses, resumes or cancels a download its own page started (its
    /// "Export", say) - the same command a tab's downloads answer to.
    pub fn control_download(&self, key: u64, action: DownloadAction) -> bool {
        self.inner.control_download(key, action)
    }

    /// Does the window's page own a download that is still running? A
    /// window this is true for is kept alive, hidden, until it is false
    /// again, instead of being closed outright (see
    /// `BrowserWindow::close_extension_popup`).
    pub fn has_active_downloads(&self) -> bool {
        self.inner.has_active_downloads()
    }
}

// ---------------------------------------------------------------------------
// Content views
// ---------------------------------------------------------------------------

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
    pub(super) attribution: Attribution,
    /// The engine's number of the navigation that started last (0: unknown).
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(super) latest_navigation: Cell<u64>,
    /// The navigation whose content the engine began to show last, and
    /// whether that content is the engine's own error page.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(super) shown_content: Cell<(u64, bool)>,
    /// Is the policy for launching external applications in place? Links to
    /// other programs are let through to the engine only if it is.
    pub external_policy: Cell<bool>,
    /// When the browser last asked the engine to give this view the focus,
    /// if the engine has not reported the focus since.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(super) focus_requested: Cell<Option<std::time::Instant>>,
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

/// What the browser is told of a page's link to another program, when the
/// engine does not report it itself: blocked, or to be asked about (the
/// browser's bar, or the site's saved answer). `page` is the address of the
/// page the link was followed from.
fn external_link_event(url: String, page: &str) -> ViewEvent {
    use crate::security::url_policy::{decide_external, ExternalDecision};
    // Whether the user clicked is not known here; it decides nothing
    // either: nothing starts without the user's consent.
    if decide_external(&url, false) == ExternalDecision::Block {
        return ViewEvent::ExternalBlocked { url };
    }
    let scheme = url
        .split(':')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    #[cfg(windows)]
    let app_name = super::win::resolve_protocol_app_name(&scheme);
    #[cfg(not(windows))]
    let app_name = {
        let mut chars = scheme.chars();
        chars
            .next()
            .map(|first| format!("{}{}", first.to_uppercase(), chars.as_str()))
            .unwrap_or_default()
    };
    ViewEvent::ExternalProtocol {
        origin: crate::navigation::origin_of(page).unwrap_or_default(),
        url,
        scheme,
        app_name,
        user_initiated: false,
    }
}

/// What a content view's engine is to do with a message a document sent
/// (see [`ContentShared::accept_message`]).
#[derive(Debug, PartialEq)]
pub enum Message {
    /// To the browser, as [`ViewEvent::Ipc`].
    Browser(String),
    /// The password page script's, as [`ViewEvent::Login`].
    Login(crate::passwords::assist::LoginMessage),
    /// The form-filling page script's, as [`ViewEvent::Autofill`].
    Autofill(crate::autofill::AutofillMessage),
    /// Dropped (and counted).
    Dropped,
}

impl ContentShared {
    /// The navigation policy, applied when the engine announces a top-level
    /// navigation. Returns whether it may proceed.
    pub fn on_navigation(&self, sink: &ViewSink, target: String) -> bool {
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
    pub(super) fn confirm(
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
                sink.send(ViewEvent::ExternalStarting {
                    url: target.clone(),
                });
                if Engine::current().capabilities().external_links_by_engine {
                    return cfg!(windows) && self.external_policy.get();
                }
                // An engine that says nothing of launches (Servo): the
                // browser asks the user itself, as WebView2 lets it. The
                // engine never goes to the link.
                sink.send(external_link_event(target, &current));
                false
            }
            NavDecision::Deny(_) => {
                self.denied_navigations
                    .set(self.denied_navigations.get() + 1);
                sink.send(ViewEvent::NavigationDenied { url: target });
                false
            }
        }
    }

    /// Decides what becomes of a message a document of the view sent
    /// (`source_url` is the document's address). Only internal pages may
    /// talk to the host, and only those the browser itself put into the
    /// view; a web page's password script may send its two messages; the
    /// rest is counted and dropped right here. A login message's text is
    /// wiped once read.
    pub fn accept_message(&self, source_url: &str, mut body: String) -> Message {
        use crate::navigation::internal::{classify_origin, OriginKind};
        // An internal page, and one the browser itself put into this
        // view: a document that got onto the internal origin any
        // other way (with a query string of somebody's choosing)
        // would still be the browser's code, but not the browser's
        // doing, and has no say.
        let trusted = matches!(
            classify_origin(self.flavor, source_url),
            OriginKind::Internal(Some(_))
        ) && self.attribution.opened_by_browser(source_url);
        // The password page script of a web page: its two messages
        // and nothing else, and only from a web page.
        if !trusted && crate::passwords::assist::is_login_message(&body) && is_web_url(source_url) {
            let message = crate::passwords::assist::parse(&body);
            zeroize::Zeroize::zeroize(&mut body);
            return message.map_or(Message::Dropped, Message::Login);
        }
        // The form-filling page script's (an engine without form filling
        // of its own): its two messages, only from a web page.
        if !trusted && crate::autofill::is_autofill_message(&body) && is_web_url(source_url) {
            return crate::autofill::parse(&body).map_or(Message::Dropped, Message::Autofill);
        }
        if !trusted || body.len() > crate::security::ipc::MAX_MESSAGE_BYTES {
            self.rejected_messages.set(self.rejected_messages.get() + 1);
            return Message::Dropped;
        }
        Message::Browser(body)
    }

    /// Hands a message a document of the view sent to the browser, if
    /// [`ContentShared::accept_message`] lets it through.
    pub fn deliver_message(&self, sink: &ViewSink, source_url: String, body: String) {
        match self.accept_message(&source_url, body) {
            Message::Browser(body) => sink.send(ViewEvent::Ipc { source_url, body }),
            Message::Login(message) => sink.send(ViewEvent::Login {
                source_url,
                message,
            }),
            Message::Autofill(message) => sink.send(ViewEvent::Autofill {
                source_url,
                message,
            }),
            Message::Dropped => {}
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

/// What an engine does for a tab's view. The browser's own bookkeeping
/// around these calls (what it asked the engine to load, the view's
/// visibility and place) is [`ContentView`]'s.
pub trait ContentBackend {
    /// Tells the engine of `context` (which the view lives in) the plan
    /// that waits there.
    fn apply_extension_plan(&self, context: &mut NetContext);
    /// Starts loading `url` in the top frame.
    fn load_url(&self, url: &str);
    /// Does the view own downloads that are still running?
    fn has_active_downloads(&self) -> bool;
    fn reload(&self, bypass_cache: bool);
    fn stop(&self);
    fn go_back(&self);
    fn go_forward(&self);
    fn can_go_back(&self) -> bool;
    fn can_go_forward(&self) -> bool;
    fn url(&self) -> String;
    fn eval(&self, script: &str);
    fn eval_with_result(&self, script: &str, done: Box<dyn Fn(String) + Send>);
    fn set_appearance(&self, appearance: Appearance);
    fn set_bounds(&self, bounds: Rect);
    fn set_visible(&self, visible: bool);
    fn raise(&self);
    fn focus(&self);
    /// The page's zoom (already kept between 25% and 500%).
    fn zoom(&self, factor: f64);
    fn print(&self);
    /// Writes the page into a PDF file at `path` the way [`Self::print`]
    /// prints it, without asking anything: how many pages it has. For an
    /// engine that prints with the browser's own code (`crate::print`);
    /// others say they cannot.
    fn print_to_pdf(&self, path: PathBuf, done: Done<usize>) {
        let _ = path;
        done(Err("this engine prints with its own dialog only".into()));
    }
    fn open_devtools(&self);
    /// Settles a download waiting for the user to choose where it is saved.
    fn resolve_download_path(&self, request: u64, path: Option<PathBuf>);
    /// Mutes or unmutes audio; false when the engine cannot.
    fn set_muted(&self, muted: bool) -> bool;
    /// Takes the page out of its own (HTML) fullscreen: the browser left it
    /// (Escape, another tab). Nothing where the engine leaves it by itself.
    fn leave_fullscreen(&self) {}
    /// Plays the page's sound at `percent` (100 as the page plays it, up to
    /// 300), on this page and the ones after it; false where the engine
    /// cannot, and the browser does it in the page (`browser::volume`).
    fn set_volume(&self, _percent: u16) -> bool {
        false
    }
    /// Asks the engine to suspend the page; false when it cannot be asked
    /// (`answered` never runs).
    fn suspend(&self, answered: Box<dyn FnOnce(bool)>) -> bool;
    fn resume(&self);
    /// Lowers or restores the page's memory target.
    fn set_low_memory(&self, low: bool);
    /// The content filter's domains added while the view is open.
    fn watch_domains(&self, domains: &[String]);
    /// Covers the block list if the view has not done so yet.
    fn start_filters(&self);
    /// Registers a further portion of the view's request filters; how many
    /// calls took.
    fn pump_filters(&self, budget: usize) -> usize;
    /// Are all of the view's request filters in place?
    fn filters_settled(&self) -> bool;
    fn set_tracking_prevention(&self, level: crate::settings::TrackingLevel);
    /// All cookies visible to the view's profile.
    fn cookies(&self) -> Vec<Cookie<'static>>;
    fn delete_cookie(&self, cookie: &Cookie<'_>);
    fn clear_browsing_data(&self, kinds: DataKinds, done: Done<()>);
    fn clear_browsing_data_blocking(&self, kinds: DataKinds, timeout: std::time::Duration);
    /// Presses and releases a mouse button (`"left"`, `"right"`) at a point
    /// of the page (CSS pixels) through the engine's own input pipeline;
    /// false where it cannot. For the self-test.
    fn synthetic_click(&self, x: f64, y: f64, button: &str) -> bool;
    /// Clears what `origin` has stored besides cookies; false where it cannot.
    fn clear_origin_storage(&self, origin: &str) -> bool;
    fn clear_all_browsing_data(&self);
    #[cfg(windows)]
    fn geometry(&self, parent: windows::Win32::Foundation::HWND) -> Option<super::win::Geometry>;
    #[cfg(windows)]
    fn is_shown(&self) -> bool;
    /// Finds `text` and selects the next (previous) match.
    fn find(&self, text: &str, backwards: bool);
    /// A new document started loading: the next find starts afresh.
    fn find_forget(&self);
    /// Clears the selection or the highlights left by `find`.
    fn find_stop(&self);
    /// Puts cookies another browser had into the view's profile: how many
    /// were added and refused, `None` where the engine offers no way to.
    fn add_cookies(&self, cookies: &[crate::migration::Cookie]) -> Option<(usize, usize)>;
    /// The cookies the view's profile would send to `uri`.
    fn read_cookies(&self, uri: &str, done: Done<Vec<StoredCookie>>);
    fn resolve_permission(&self, request: u64, allow: Option<bool>);
    fn select_context_menu_item(&self, request: u64, item: Option<i32>);
    /// Gives the view to another window of the browser; whether it moved.
    fn reparent(&self, parent: &Parent<'_>) -> bool;
    /// The browser's tab the view shows, for an engine whose extensions the
    /// browser runs (their content scripts go by tab).
    fn set_tab(&self, _tab: u64) {}
    /// A method of the engine's DevTools protocol, in the process.
    fn devtools_call(&self, method: &str, params: &str, done: Done<String>);
    /// A picture of what the view shows, as PNG.
    fn capture_png(&self, done: Done<Vec<u8>>);
    /// Closes the engine's own downloads window over the view.
    fn close_download_dialog(&self);
    /// Is the engine's own downloads window open? `None` where it has none.
    fn download_dialog_open(&self) -> Option<bool>;
    fn control_download(&self, key: u64, action: DownloadAction) -> bool;
    /// Answers a page's dialog the view reported (`ViewEvent::Dialog`): OK
    /// (with the text typed, for a prompt) or Cancel.
    fn answer_dialog(&self, request: u64, ok: bool, value: Option<String>) {
        let _ = (request, ok, value);
    }
}

/// A WebView showing a tab.
pub struct ContentView {
    pub id: ViewId,
    pub shared: Rc<ContentShared>,
    inner: Box<dyn ContentBackend>,
    _live: LiveView,
    /// Last visibility given to the engine (each change is a call into it).
    visible: Cell<bool>,
    /// The window layout this view's bounds were last set for.
    layout_epoch: Cell<u64>,
}

pub fn create_content_view(
    parent: &Parent<'_>,
    context: &mut NetContext,
    spec: ContentSpec,
    sink: ViewSink,
) -> Result<ContentView> {
    let flavor = spec.flavor;
    let shared = Rc::new(ContentShared {
        current_url: RefCell::new(String::new()),
        pending_url: RefCell::new(String::new()),
        frame_navigations: crate::privacy::FrameNavigations::default(),
        filter: spec.settings.filter.clone(),
        attribution: Attribution::new(flavor, spec.url.as_deref()),
        latest_navigation: Cell::new(0),
        shown_content: Cell::new((0, false)),
        external_policy: Cell::new(false),
        focus_requested: Cell::new(None),
        file_urls_enabled: Cell::new(spec.settings.file_urls),
        rejected_messages: Cell::new(0),
        denied_navigations: Cell::new(0),
        download_dir: Rc::new(RefCell::new(spec.settings.download_dir.clone())),
        ask_download_location: Rc::new(Cell::new(spec.settings.ask_download_location)),
        active_downloads: Cell::new(0),
        flavor,
    });
    let backend = context.backend.clone();
    let inner = backend.create_content_view(parent, context, &spec, shared.clone(), sink)?;
    Ok(ContentView {
        id: spec.id,
        shared,
        inner,
        _live: LiveView::new(&context.live),
        visible: Cell::new(spec.visible),
        layout_epoch: Cell::new(0),
    })
}

impl ContentView {
    /// Tells the engine of `context` (which this view lives in) the plan
    /// that waits there.
    pub fn apply_extension_plan(&self, context: &mut NetContext) {
        self.inner.apply_extension_plan(context);
    }

    /// Navigates as the browser (address bar, bookmark, restore...). The
    /// navigation policy lets such navigations reach internal pages and files.
    pub fn navigate(&self, platform_url: &str) {
        self.shared.attribution.expect(platform_url);
        self.inner.load_url(platform_url);
    }

    /// Navigates by replacing the current history entry (used for the error
    /// page, so that Back leaves the error instead of retrying it).
    pub fn navigate_replacing(&self, platform_url: &str) {
        self.shared.attribution.expect(platform_url);
        match serde_json::to_string(platform_url) {
            Ok(literal) => self.eval(&format!("location.replace({literal})")),
            Err(_) => self.navigate(platform_url),
        }
    }

    /// Leaves the view with nothing but its downloads: the page is replaced
    /// by a blank one and silenced. For the view of a closed tab that is
    /// only kept so that a transfer can finish - its page must not go on
    /// running where nobody can see it.
    pub fn park(&self) {
        self.set_muted(true);
        self.navigate("about:blank");
    }

    /// Does this view own downloads that are still running?
    pub fn has_active_downloads(&self) -> bool {
        self.inner.has_active_downloads()
    }

    pub fn reload(&self, bypass_cache: bool) {
        let url = self.shared.current_url.borrow().clone();
        self.shared.attribution.expect(&url);
        self.inner.reload(bypass_cache);
    }

    pub fn stop(&self) {
        self.inner.stop();
    }

    pub fn go_back(&self) {
        self.shared.attribution.expect_history_step();
        self.inner.go_back();
    }

    pub fn go_forward(&self) {
        self.shared.attribution.expect_history_step();
        self.inner.go_forward();
    }

    pub fn can_go_back(&self) -> bool {
        self.inner.can_go_back()
    }

    pub fn can_go_forward(&self) -> bool {
        self.inner.can_go_forward()
    }

    pub fn url(&self) -> String {
        self.inner.url()
    }

    pub fn eval(&self, script: &str) {
        self.inner.eval(script);
    }

    /// Evaluates script and passes the JSON result to `done`.
    pub fn eval_with_result(&self, script: &str, done: impl Fn(String) + Send + 'static) {
        self.inner.eval_with_result(script, Box::new(done));
    }

    /// Follows a change of the theme: the background painted before a
    /// document renders, and the color scheme the engine offers to pages.
    pub fn set_appearance(&self, appearance: Appearance) {
        self.inner.set_appearance(appearance);
    }

    pub fn set_bounds(&self, bounds: Rect) {
        self.inner.set_bounds(bounds);
    }

    pub fn set_visible(&self, visible: bool) {
        if self.visible.replace(visible) != visible {
            self.inner.set_visible(visible);
        }
    }

    /// Places the view for the window layout numbered `epoch`, unless that
    /// has been done already. Returns whether the engine had to be told.
    pub fn place(&self, bounds: Rect, epoch: u64) -> bool {
        if self.layout_epoch.replace(epoch) == epoch {
            return false;
        }
        self.set_bounds(bounds);
        true
    }

    /// Moves the view above its sibling views.
    pub fn raise(&self) {
        self.inner.raise();
    }

    /// Gives the view the keyboard focus. The engine will report "focused"
    /// for it later; that report is then known to be the browser's doing
    /// and not a click into the page.
    pub fn focus(&self) {
        self.shared
            .focus_requested
            .set(Some(std::time::Instant::now()));
        self.inner.focus();
    }

    pub fn zoom(&self, factor: f64) {
        self.inner.zoom(factor.clamp(0.25, 5.0));
    }

    pub fn print(&self) {
        self.inner.print();
    }

    /// See [`ContentBackend::print_to_pdf`].
    pub fn print_to_pdf(&self, path: PathBuf, done: Done<usize>) {
        self.inner.print_to_pdf(path, done);
    }

    pub fn open_devtools(&self) {
        self.inner.open_devtools();
    }

    pub fn set_file_urls_enabled(&self, enabled: bool) {
        self.shared.file_urls_enabled.set(enabled);
    }

    pub fn set_download_dir(&self, dir: PathBuf) {
        *self.shared.download_dir.borrow_mut() = dir;
    }

    pub fn set_ask_download_location(&self, ask: bool) {
        self.shared.ask_download_location.set(ask);
    }

    /// Settles a download that waits for the user to choose where it is
    /// saved (`DownloadEvent::ChoosePath`): `Some` saves it there, `None`
    /// cancels it.
    pub fn resolve_download_path(&self, request: u64, path: Option<PathBuf>) {
        self.inner.resolve_download_path(request, path);
    }

    pub fn rejected_messages(&self) -> u64 {
        self.shared.rejected_messages.get()
    }

    pub fn denied_navigations(&self) -> u64 {
        self.shared.denied_navigations.get()
    }

    /// Mutes or unmutes audio. Returns false when unsupported.
    pub fn set_muted(&self, muted: bool) -> bool {
        self.inner.set_muted(muted)
    }

    /// Takes the page out of its own (HTML) fullscreen, where the engine
    /// needs telling that the browser left it.
    pub fn leave_fullscreen(&self) {
        self.inner.leave_fullscreen();
    }

    /// Plays the page's sound at `percent` (100 as the page plays it);
    /// false where the engine cannot and the page must be asked to.
    pub fn set_volume(&self, percent: u16) -> bool {
        self.inner.set_volume(percent)
    }

    /// Asks the engine to suspend the page (scripts paused). The view must
    /// be hidden. Whether the engine did comes later, to `answered`;
    /// returns false when the request could not be made (`answered` is then
    /// never called).
    pub fn suspend(&self, answered: impl FnOnce(bool) + 'static) -> bool {
        self.inner.suspend(Box::new(answered))
    }

    pub fn resume(&self) {
        self.inner.resume();
    }

    /// Lowers or restores the page's memory target.
    pub fn set_low_memory(&self, low: bool) {
        self.inner.set_low_memory(low);
    }

    /// Makes requests to these (newly listed) domains visible to the content
    /// filter of this view. Views cover the list they are created with;
    /// this covers rules added while the view is open.
    pub fn watch_domains(&self, domains: &[String]) {
        self.inner.watch_domains(domains);
    }

    /// Covers the block list if the view has not done so yet (blocking was
    /// switched off when it was created).
    pub fn start_filters(&self) {
        self.inner.start_filters();
    }

    /// Registers a further portion of this view's request filters with the
    /// engine. Returns the number of calls that took.
    pub fn pump_filters(&self, budget: usize) -> usize {
        self.inner.pump_filters(budget)
    }

    /// Are all of this view's request filters in place?
    pub fn filters_settled(&self) -> bool {
        self.inner.filters_settled()
    }

    /// Applies the engine's tracking prevention level to this view's profile.
    pub fn set_tracking_prevention(&self, level: crate::settings::TrackingLevel) {
        self.inner.set_tracking_prevention(level);
    }

    /// All cookies visible to this view's profile.
    pub fn cookies(&self) -> Vec<Cookie<'static>> {
        self.inner.cookies()
    }

    pub fn delete_cookie(&self, cookie: &Cookie<'_>) {
        self.inner.delete_cookie(cookie);
    }

    /// Clears browsing data of the profile this view belongs to: the store
    /// of its network context, shared by every tab of that context.
    pub fn clear_browsing_data(
        &self,
        kinds: DataKinds,
        done: impl FnOnce(std::result::Result<(), String>) + 'static,
    ) {
        self.inner.clear_browsing_data(kinds, Box::new(done));
    }

    /// Clears data of this view's store and waits for it (used while the
    /// browser is closing).
    pub fn clear_browsing_data_blocking(&self, kinds: DataKinds, timeout: std::time::Duration) {
        self.inner.clear_browsing_data_blocking(kinds, timeout);
    }

    /// Presses and releases the right mouse button at a point of the page
    /// (CSS pixels), through the engine's own input pipeline. Returns false
    /// where the engine integration cannot do it. For the self-test.
    pub fn synthetic_right_click(&self, x: f64, y: f64) -> bool {
        self.inner.synthetic_click(x, y, "right")
    }

    /// Presses and releases the left mouse button at a point of the page:
    /// a click the engine takes for the user's own.
    pub fn synthetic_left_click(&self, x: f64, y: f64) -> bool {
        self.inner.synthetic_click(x, y, "left")
    }

    /// Clears what `origin` has stored besides cookies. Returns false where
    /// the engine integration cannot do it.
    pub fn clear_origin_storage(&self, origin: &str) -> bool {
        self.inner.clear_origin_storage(origin)
    }

    /// Clears every kind of browsing data of this view's profile.
    pub fn clear_all_browsing_data(&self) {
        self.inner.clear_all_browsing_data();
    }

    /// Outer rectangle of the view (x, y, width, height) and the parent's
    /// client size, in physical pixels.
    #[cfg(windows)]
    pub fn geometry(
        &self,
        parent: windows::Win32::Foundation::HWND,
    ) -> Option<super::win::Geometry> {
        self.inner.geometry(parent)
    }

    /// Whether the view is shown (its window is visible).
    #[cfg(windows)]
    pub fn is_shown(&self) -> bool {
        self.inner.is_shown()
    }

    /// Searches the page for `text`, selecting the next (or previous) match:
    /// with the engine's own find where it has one (all matches highlighted,
    /// the count reported), otherwise with the page's `window.find`.
    pub fn find(&self, text: &str, backwards: bool) {
        self.inner.find(text, backwards);
    }

    /// A new document started loading: the next find starts afresh.
    pub fn find_forget(&self) {
        self.inner.find_forget();
    }

    /// Clears the selection or the highlights left by `find`.
    pub fn find_stop(&self) {
        self.inner.find_stop();
    }

    /// Puts cookies another browser had into this view's engine profile.
    /// `None` where the engine offers no way to (the development shell).
    pub fn add_cookies(&self, cookies: &[crate::migration::Cookie]) -> Option<(usize, usize)> {
        self.inner.add_cookies(cookies)
    }

    /// The cookies this view's engine profile would send to `uri` (the
    /// self-test reads back an import with it).
    pub fn read_cookies(
        &self,
        uri: &str,
        done: impl FnOnce(std::result::Result<Vec<StoredCookie>, String>) + 'static,
    ) {
        self.inner.read_cookies(uri, Box::new(done));
    }

    /// The browser's tab the view shows (it changes when it moves).
    pub fn set_tab(&self, tab: u64) {
        self.inner.set_tab(tab);
    }

    /// Answers a pending site permission request.
    pub fn resolve_permission(&self, request: u64, allow: Option<bool>) {
        self.inner.resolve_permission(request, allow);
    }

    /// Completes a page context menu: `item` is the chosen engine command, or
    /// `None` when the menu was dismissed.
    pub fn select_context_menu_item(&self, request: u64, item: Option<i32>) {
        self.inner.select_context_menu_item(request, item);
    }

    /// Gives the view to another window of the browser (a tab moved
    /// there). The page goes on as it was.
    pub fn reparent(&self, parent: &Parent<'_>) -> bool {
        self.inner.reparent(parent)
    }

    /// Calls a method of the engine's DevTools protocol in this view,
    /// inside the process (no debugging port): the self-test's virtual
    /// authenticator. `Err` where the engine has no such protocol.
    pub fn devtools_call(
        &self,
        method: &str,
        params: &str,
        done: impl FnOnce(std::result::Result<String, String>) + 'static,
    ) {
        self.inner.devtools_call(method, params, Box::new(done));
    }

    /// A picture of what this view shows, as PNG.
    pub fn capture_png(&self, done: impl FnOnce(std::result::Result<Vec<u8>, String>) + 'static) {
        self.inner.capture_png(Box::new(done));
    }

    /// Closes the engine's own downloads window over this view: the
    /// browser's list of downloads opens in its place.
    pub fn close_download_dialog(&self) {
        self.inner.close_download_dialog();
    }

    /// Is the engine's own downloads window open over this view (the
    /// self-test)? `None` where the engine has none.
    pub fn download_dialog_open(&self) -> Option<bool> {
        self.inner.download_dialog_open()
    }

    /// Pauses, resumes or cancels one of this view's downloads.
    pub fn control_download(&self, key: u64, action: DownloadAction) -> bool {
        self.inner.control_download(key, action)
    }

    /// Answers a page's dialog (`ViewEvent::Dialog`): OK, with the text
    /// typed for a prompt, or Cancel.
    pub fn answer_dialog(&self, request: u64, ok: bool, value: Option<String>) {
        self.inner.answer_dialog(request, ok, value);
    }
}

// ---------------------------------------------------------------------------
// The engine's interface (`super::engine`), as the browser's views offer it
// ---------------------------------------------------------------------------

macro_rules! engine_view {
    ($view:ty) => {
        impl super::engine::EngineView for $view {
            fn eval(&self, script: &str) {
                <$view>::eval(self, script);
            }
            fn eval_with_result(&self, script: &str, done: impl Fn(String) + Send + 'static) {
                // An extension's window says whether the script was sent;
                // when it was not, `done` is never called - as for the others.
                let _ = <$view>::eval_with_result(self, script, done);
            }
            fn set_bounds(&self, bounds: Rect) {
                <$view>::set_bounds(self, bounds);
            }
            fn set_visible(&self, visible: bool) {
                <$view>::set_visible(self, visible);
            }
            fn focus(&self) {
                <$view>::focus(self);
            }
            fn raise(&self) {
                <$view>::raise(self);
            }
            fn url(&self) -> String {
                <$view>::url(self)
            }
            fn open_devtools(&self) {
                <$view>::open_devtools(self);
            }
        }
    };
}

engine_view!(UiView);
engine_view!(ExtensionPopupView);
engine_view!(ContentView);

impl super::engine::PageView for ContentView {
    fn navigate(&self, platform_url: &str) {
        ContentView::navigate(self, platform_url);
    }
    fn navigate_replacing(&self, platform_url: &str) {
        ContentView::navigate_replacing(self, platform_url);
    }
    fn reload(&self, bypass_cache: bool) {
        ContentView::reload(self, bypass_cache);
    }
    fn stop(&self) {
        ContentView::stop(self);
    }
    fn go_back(&self) {
        ContentView::go_back(self);
    }
    fn go_forward(&self) {
        ContentView::go_forward(self);
    }
    fn can_go_back(&self) -> bool {
        ContentView::can_go_back(self)
    }
    fn can_go_forward(&self) -> bool {
        ContentView::can_go_forward(self)
    }
    fn zoom(&self, factor: f64) {
        ContentView::zoom(self, factor);
    }
    fn print(&self) {
        ContentView::print(self);
    }
    fn find(&self, text: &str, backwards: bool) {
        ContentView::find(self, text, backwards);
    }
    fn find_stop(&self) {
        ContentView::find_stop(self);
    }
    fn set_muted(&self, muted: bool) -> bool {
        ContentView::set_muted(self, muted)
    }
    fn suspend(&self, answered: impl FnOnce(bool) + 'static) -> bool {
        ContentView::suspend(self, answered)
    }
    fn resume(&self) {
        ContentView::resume(self);
    }
    fn capture_png(&self, done: impl FnOnce(std::result::Result<Vec<u8>, String>) + 'static) {
        ContentView::capture_png(self, done);
    }
    fn set_download_dir(&self, dir: PathBuf) {
        ContentView::set_download_dir(self, dir);
    }
    fn set_ask_download_location(&self, ask: bool) {
        ContentView::set_ask_download_location(self, ask);
    }
    fn resolve_permission(&self, request: u64, allow: Option<bool>) {
        ContentView::resolve_permission(self, request, allow);
    }
    fn select_context_menu_item(&self, request: u64, item: Option<i32>) {
        ContentView::select_context_menu_item(self, request, item);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_css_radius_scales_with_the_windows_dpi() {
        // 100%: the document's own pixels are the window's.
        assert_eq!(physical_radius_px(10.0, 96), 10);
        // 150% and 200%: the same curve, as many physical pixels wide.
        assert_eq!(physical_radius_px(10.0, 144), 15);
        assert_eq!(physical_radius_px(10.0, 192), 20);
        // Rounds rather than truncating, and never goes negative.
        assert_eq!(physical_radius_px(10.0, 120), 13);
        assert_eq!(physical_radius_px(0.0, 192), 0);
    }

    fn shared(initial: Option<&str>) -> ContentShared {
        let flavor = UrlFlavor::CustomScheme;
        ContentShared {
            current_url: RefCell::new(String::new()),
            pending_url: RefCell::new(String::new()),
            frame_navigations: crate::privacy::FrameNavigations::default(),
            filter: Default::default(),
            attribution: Attribution::new(flavor, initial),
            latest_navigation: Cell::new(0),
            shown_content: Cell::new((0, false)),
            external_policy: Cell::new(false),
            focus_requested: Cell::new(None),
            file_urls_enabled: Cell::new(false),
            rejected_messages: Cell::new(0),
            denied_navigations: Cell::new(0),
            download_dir: Rc::new(RefCell::new(PathBuf::new())),
            ask_download_location: Rc::new(Cell::new(false)),
            active_downloads: Cell::new(0),
            flavor,
        }
    }

    fn settings_page() -> String {
        crate::navigation::internal::platform_url(
            UrlFlavor::CustomScheme,
            crate::navigation::internal::InternalPage::Settings,
            "",
            "",
        )
    }

    #[test]
    fn only_a_page_the_browser_opened_talks_to_it() {
        let page = settings_page();
        let view = shared(Some(&page));
        assert_eq!(
            view.accept_message(&page, r#"{"cmd":"settings.get"}"#.into()),
            Message::Browser(r#"{"cmd":"settings.get"}"#.into())
        );
        assert_eq!(view.rejected_messages.get(), 0);

        // The same internal page, not put there by the browser.
        let elsewhere = shared(Some("https://example.com/"));
        assert_eq!(
            elsewhere.accept_message(&page, r#"{"cmd":"settings.get"}"#.into()),
            Message::Dropped
        );
        // A web page.
        assert_eq!(
            elsewhere.accept_message("https://example.com/", r#"{"cmd":"tabs.close"}"#.into()),
            Message::Dropped
        );
        assert_eq!(elsewhere.rejected_messages.get(), 2);
    }

    #[test]
    fn another_programs_link_is_asked_about_with_the_pages_site() {
        match external_link_event(
            "tg://resolve?domain=velocity".into(),
            "https://site.example:8443/page?q=1",
        ) {
            ViewEvent::ExternalProtocol {
                url,
                origin,
                scheme,
                app_name,
                ..
            } => {
                assert_eq!(url, "tg://resolve?domain=velocity");
                assert_eq!(origin, "https://site.example:8443");
                assert_eq!(scheme, "tg");
                assert!(!app_name.is_empty());
            }
            other => panic!("not asked about: {other:?}"),
        }
    }

    #[test]
    fn a_dangerous_programs_link_is_blocked_and_no_page_gives_a_site() {
        assert!(matches!(
            external_link_event("ms-msdt:/id PCWDiagnostic".into(), "https://site.example/"),
            ViewEvent::ExternalBlocked { .. }
        ));
        match external_link_event("mailto:a@example.com".into(), "about:blank") {
            ViewEvent::ExternalProtocol { origin, .. } => assert_eq!(origin, ""),
            other => panic!("not asked about: {other:?}"),
        }
    }

    #[test]
    fn a_message_too_long_is_dropped_even_from_the_browsers_page() {
        let page = settings_page();
        let view = shared(Some(&page));
        let long = format!(
            r#"{{"cmd":"x","pad":"{}"}}"#,
            "x".repeat(crate::security::ipc::MAX_MESSAGE_BYTES)
        );
        assert_eq!(view.accept_message(&page, long), Message::Dropped);
        assert_eq!(view.rejected_messages.get(), 1);
    }

    #[test]
    fn a_web_page_sends_its_password_scripts_messages_and_no_others() {
        let view = shared(Some("https://example.com/"));
        assert_eq!(
            view.accept_message(
                "https://example.com/login",
                r#"{"velocity_login":{"kind":"form"}}"#.into()
            ),
            Message::Login(crate::passwords::assist::LoginMessage::Form)
        );
        // Ill-formed: dropped, and not counted as a page knocking.
        assert_eq!(
            view.accept_message(
                "https://example.com/login",
                r#"{"velocity_login":{"kind":"other"}}"#.into()
            ),
            Message::Dropped
        );
        assert_eq!(view.rejected_messages.get(), 0);
        // Not from a web page: the login script's form is no pass.
        assert_eq!(
            view.accept_message(
                "file:///C:/page.html",
                r#"{"velocity_login":{"kind":"form"}}"#.into()
            ),
            Message::Dropped
        );
        assert_eq!(view.rejected_messages.get(), 1);
    }
}
