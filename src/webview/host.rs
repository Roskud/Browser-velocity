//! Creation and control of WebViews (through wry).
//!
//! Two kinds of WebView exist:
//!
//! * **UI views** show the trusted browser UI (`velocity-ui` bundle). They can
//!   never navigate anywhere else.
//! * **Content views** show tabs: web pages and the `velocity://` pages. Their
//!   navigations are checked against the navigation policy, and messages from
//!   documents that are not internal pages are dropped before they reach the
//!   browser.
//!
//! Everything WebView2-specific that wry does not expose lives in `win.rs`.

#[cfg(not(windows))]
use std::borrow::Cow;
use std::{
    cell::{Cell, RefCell},
    path::PathBuf,
    rc::Rc,
};

#[cfg(not(windows))]
use wry::http::Response;
use wry::{
    dpi::{LogicalPosition, LogicalSize},
    http::Request,
    NewWindowResponse, PageLoadEvent, WebView, WebViewBuilder,
};

use super::events::{ViewEvent, ViewId};
use crate::{
    browser::layout::Rect,
    navigation::{
        internal::{classify_origin, OriginKind, UrlFlavor},
        UI_PROTOCOL,
    },
    security::{
        attribution::{Attribution, NavKind, Verdict},
        ipc::MAX_MESSAGE_BYTES,
        url_policy::{decide_navigation, NavContext, NavDecision},
    },
    ui::Bundle,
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

#[cfg(windows)]
fn engine_theme(theme: crate::settings::Theme) -> wry::Theme {
    match theme {
        crate::settings::Theme::Dark => wry::Theme::Dark,
        crate::settings::Theme::Light => wry::Theme::Light,
        crate::settings::Theme::System => wry::Theme::Auto,
    }
}

/// Gives a view its background and tells the engine which color scheme
/// pages are to be offered. On Windows the scheme belongs to the engine
/// profile, so telling it through any view of a profile reaches all of them;
/// WebKitGTK takes it from GTK's preference of a dark theme, which is the
/// whole process's - and which the browser's own documents see as well.
fn apply_appearance(webview: &WebView, appearance: Appearance) {
    let _ = webview.set_background_color(appearance.background());
    #[cfg(windows)]
    {
        use wry::WebViewExtWindows;
        if let Err(err) = webview.set_theme(engine_theme(appearance.theme)) {
            tracing::debug!(%err, "the engine did not take the color scheme");
        }
    }
    #[cfg(not(windows))]
    {
        use gtk::prelude::*;
        if let Some(settings) = gtk::Settings::default() {
            if settings.is_gtk_application_prefer_dark_theme() != appearance.dark {
                settings.set_gtk_application_prefer_dark_theme(appearance.dark);
            }
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum HostError {
    #[error("WebView error: {0}")]
    Wry(#[from] wry::Error),
    #[error("{0}")]
    Platform(String),
}

pub type Result<T> = std::result::Result<T, HostError>;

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

/// A network context: one WebView2 environment (browser process group) with
/// its own user data folder and browser arguments. Tabs with different proxy
/// settings live in different contexts.
pub struct NetContext {
    pub name: String,
    pub data_dir: PathBuf,
    pub browser_args: String,
    /// Loopback port of the Velocity gateway serving this context, if any.
    pub gateway_port: Option<u16>,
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
    #[cfg(windows)]
    pub(super) environment:
        Option<webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2Environment>,
    #[cfg(not(windows))]
    web_context: wry::WebContext,
}

impl NetContext {
    pub fn new(
        name: &str,
        data_dir: PathBuf,
        browser_args: String,
        gateway_port: Option<u16>,
        extensions: bool,
    ) -> NetContext {
        NetContext {
            extensions,
            webrtc_guarded: false,
            extension_plan: None,
            extension_plan_told: Rc::new(Cell::new(None)),
            name: name.to_string(),
            #[cfg(not(windows))]
            web_context: wry::WebContext::new(Some(data_dir.clone())),
            data_dir,
            browser_args,
            gateway_port,
            live: Rc::new(Cell::new(0)),
            #[cfg(windows)]
            environment: None,
        }
    }

    /// How many tab views live in this context right now. While it is not
    /// zero the context's data folder is in use by the web engine.
    pub fn live_views(&self) -> usize {
        self.live.get()
    }

    /// Roles of this context's engine processes, when the engine reports them.
    pub fn process_kinds(&self) -> Vec<(u32, String)> {
        #[cfg(windows)]
        {
            self.environment
                .as_ref()
                .map(super::win::process_kinds)
                .unwrap_or_default()
        }
        #[cfg(not(windows))]
        {
            Vec::new()
        }
    }

    /// Has a WebView been created in this context yet?
    pub fn is_started(&self) -> bool {
        #[cfg(windows)]
        {
            self.environment.is_some()
        }
        #[cfg(not(windows))]
        {
            true
        }
    }
}

fn to_wry_rect(rect: Rect) -> wry::Rect {
    wry::Rect {
        position: LogicalPosition::new(rect.x, rect.y).into(),
        size: LogicalSize::new(rect.width.max(0.0), rect.height.max(0.0)).into(),
    }
}

#[cfg(not(windows))]
fn protocol_response(bundle: Bundle, request: &Request<Vec<u8>>) -> Response<Cow<'static, [u8]>> {
    let fetch_dest = request
        .headers()
        .get("sec-fetch-dest")
        .and_then(|value| value.to_str().ok());
    let asset = crate::ui::serve(
        bundle,
        &request.uri().to_string(),
        request.method().as_str(),
        fetch_dest,
    );
    let mut builder = Response::builder()
        .status(asset.status)
        .header("Content-Type", asset.content_type);
    for (name, value) in &asset.headers {
        builder = builder.header(*name, value.as_str());
    }
    builder.body(asset.body).unwrap_or_else(|_| {
        Response::builder()
            .status(500)
            .body(Cow::Borrowed(&b""[..]))
            .expect("static response")
    })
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

impl NetContext {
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

    /// Carries out the waiting plan through `webview`, if there is one and
    /// the engine is not busy with another (the caller comes back when that
    /// one has been answered).
    fn apply_extension_plan(&mut self, webview: &WebView) {
        // An answer that does not come - the view it was asked through is
        // gone, say - must not keep every later plan waiting.
        const GIVEN_UP_AFTER: std::time::Duration = std::time::Duration::from_secs(30);
        if self
            .extension_plan_told
            .get()
            .is_some_and(|told| told.elapsed() < GIVEN_UP_AFTER)
        {
            return;
        }
        let Some(plan) = self.extension_plan.take() else {
            return;
        };
        #[cfg(windows)]
        {
            if self.extensions {
                use crate::extensions::store;
                let ExtensionPlan { wanted, done } = plan;
                let synced = store::read_synced(&self.data_dir);
                // A version the engine was not given yet is installed over
                // the one it has.
                let renew = wanted
                    .iter()
                    .filter(|extension| synced.get(&extension.id) != Some(&extension.directory))
                    .map(|extension| extension.id.clone())
                    .collect();
                // Written down before the engine has them: should its answer
                // never come, they are still known as the browser's.
                let ahead = store::synced_ahead(
                    &synced,
                    wanted.iter().map(|extension| extension.id.as_str()),
                );
                if ahead != synced {
                    store::write_synced(&self.data_dir, &ahead);
                }
                let given_before: Vec<String> = synced.into_keys().collect();
                let told = self.extension_plan_told.clone();
                let asked = std::time::Instant::now();
                told.set(Some(asked));
                return super::win::sync_extensions(
                    webview,
                    ExtensionOrder {
                        wanted,
                        renew,
                        given_before: given_before.clone(),
                        done: Box::new(move |mut report| {
                            report.given_before = given_before;
                            // An answer after this plan was given up on: a
                            // later plan may have been told since, and what
                            // this one saw is not written down.
                            report.late = told.get() != Some(asked);
                            if !report.late {
                                told.set(None);
                            }
                            done(report)
                        }),
                    },
                );
            }
        }
        let _ = webview;
        (plan.done)(crate::extensions::EngineReport {
            unavailable: Some(if cfg!(windows) {
                "extensions are not allowed in this run of the engine".into()
            } else {
                "extensions need the WebView2 engine".into()
            }),
            ..Default::default()
        });
    }
}

/// Which protocols a view serves (Windows registers them per WebView).
#[derive(Clone, Copy, PartialEq, Eq)]
enum ViewClass {
    Ui,
    Content,
    /// An extension's window: it serves none of the browser's documents.
    Extension,
}

#[cfg(not(windows))]
fn with_protocol(builder: WebViewBuilder<'_>, bundle: Bundle) -> WebViewBuilder<'_> {
    builder.with_custom_protocol(bundle.protocol().to_string(), move |_id, request| {
        protocol_response(bundle, &request)
    })
}

/// How long the web engine gets to start before it is reported as broken.
#[cfg(windows)]
const ENVIRONMENT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(45);

/// Creates a WebView in `context`, applying `configure` to the builder.
/// Keeps WebRTC to the proxy in the documents of a guarded context (see
/// `webrtc_guard.js`).
pub const WEBRTC_GUARD: &str = include_str!("webrtc_guard.js");

/// The guard first, before anything the caller adds, in every view of a
/// guarded context: tabs, popups and extension windows alike.
fn guarded(builder: WebViewBuilder<'_>, guard: bool) -> WebViewBuilder<'_> {
    if guard {
        builder.with_initialization_script(WEBRTC_GUARD)
    } else {
        builder
    }
}

fn create_view(
    parent: &Parent<'_>,
    context: &mut NetContext,
    class: ViewClass,
    private: bool,
    configure: impl for<'a> Fn(WebViewBuilder<'a>) -> WebViewBuilder<'a>,
) -> Result<WebView> {
    let guard = context.webrtc_guarded;
    #[cfg(windows)]
    {
        use wry::WebViewBuilderExtWindows;
        // The browser's own documents are served by a handler of this
        // module's (`win::attach_bundle`) under their own schemes, not by
        // wry, which can only offer them as `https://<name>.localhost`.
        // The view is given no address to load here: its first document is
        // asked for by the caller, once the handler is in place.
        let build = |environment| -> Result<WebView> {
            let builder = WebViewBuilder::new().with_environment(environment);
            let webview = configure(guarded(builder, guard))
                .with_incognito(private)
                .build_as_child(parent.window)?;
            match class {
                ViewClass::Ui => super::win::attach_bundle(&webview, Bundle::Ui),
                ViewClass::Content => super::win::attach_bundle(&webview, Bundle::Internal),
                ViewClass::Extension => {}
            }
            Ok(webview)
        };
        // A private view has a profile of its own, in which extensions do
        // not run: the plan is for the context's ordinary profile. An
        // extension's window lives a moment and leaves plans to the others.
        let carries_plans = !private && class != ViewClass::Extension;
        if let Some(environment) = context.environment.clone() {
            let webview = build(environment)?;
            if carries_plans {
                context.apply_extension_plan(&webview);
            }
            return Ok(webview);
        }
        std::fs::create_dir_all(&context.data_dir)
            .map_err(|e| HostError::Platform(e.to_string()))?;
        // First WebView of the context: create its environment. If a browser
        // process from a previous run (started with different arguments) is
        // still shutting down, creation fails until it is gone, so retry
        // for as long as ENVIRONMENT_TIMEOUT allows.
        let mut last_error = String::new();
        let deadline = std::time::Instant::now() + ENVIRONMENT_TIMEOUT;
        // Bounded by the deadline alone, not by a fixed attempt count: a
        // previous run's browser process that is still shutting down can
        // make every attempt fail fast, and the point of ENVIRONMENT_TIMEOUT
        // is to keep trying for its whole duration regardless of how many
        // quick failures that takes.
        let mut attempt = 0u32;
        while let Some(remaining) = deadline.checked_duration_since(std::time::Instant::now()) {
            attempt += 1;
            match super::win::create_environment(
                &context.data_dir,
                &context.browser_args,
                context.extensions,
                remaining,
            ) {
                Ok(environment) => {
                    context.environment = Some(environment.clone());
                    let webview = build(environment)?;
                    if carries_plans {
                        context.apply_extension_plan(&webview);
                    }
                    return Ok(webview);
                }
                Err(err) => {
                    tracing::warn!(attempt, %err, context = %context.name, "WebView2 environment not ready");
                    last_error = err;
                    // The window's messages keep being handled while it waits.
                    let (_never, nothing) = std::sync::mpsc::channel::<()>();
                    let _ = super::win::pump_until(&nothing, std::time::Duration::from_millis(250));
                }
            }
        }
        Err(HostError::Platform(last_error))
    }
    #[cfg(not(windows))]
    {
        use wry::WebViewBuilderExtUnix;
        let _ = class;
        if private {
            // wry gives incognito views their own ephemeral context, so the
            // protocols have to be registered on the view itself.
            let builder = WebViewBuilder::new().with_incognito(true);
            let builder = with_protocol(with_protocol(builder, Bundle::Ui), Bundle::Internal);
            return Ok(configure(guarded(builder, guard)).build_gtk(parent.fixed)?);
        }
        // WebKit registers custom protocols per context, once.
        let need_ui = !context
            .web_context
            .is_custom_protocol_registered(UI_PROTOCOL);
        let need_internal = !context
            .web_context
            .is_custom_protocol_registered(crate::navigation::INTERNAL_PROTOCOL);
        let gateway_port = context.gateway_port;
        let mut builder = WebViewBuilder::new_with_web_context(&mut context.web_context);
        if need_ui {
            builder = with_protocol(builder, Bundle::Ui);
        }
        if need_internal {
            builder = with_protocol(builder, Bundle::Internal);
        }
        if let Some(port) = gateway_port {
            builder = builder.with_proxy_config(wry::ProxyConfig::Http(wry::ProxyEndpoint {
                host: "127.0.0.1".into(),
                port: port.to_string(),
            }));
        }
        Ok(configure(guarded(builder, guard)).build_gtk(parent.fixed)?)
    }
}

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

/// A WebView showing the trusted browser UI.
pub struct UiView {
    pub id: ViewId,
    webview: WebView,
    #[cfg_attr(not(windows), allow(dead_code))]
    rounded: bool,
}

pub fn create_ui_view(
    parent: &Parent<'_>,
    context: &mut NetContext,
    spec: UiSpec,
    sink: ViewSink,
) -> Result<UiView> {
    let origin = spec.flavor.origin(UI_PROTOCOL);
    let url = format!("{origin}/{}", spec.document);
    let flavor = spec.flavor;
    let webview = create_view(parent, context, ViewClass::Ui, false, |builder| {
        let ipc_sink = sink.clone();
        // On Windows the document is asked for below, once it can be served.
        #[cfg(not(windows))]
        let builder = builder.with_url(url.clone());
        let builder = builder
            .with_bounds(to_wry_rect(spec.bounds))
            .with_visible(spec.visible)
            .with_focused(false)
            .with_background_color(spec.appearance.background())
            .with_devtools(spec.devtools)
            .with_hotkeys_zoom(false)
            .with_back_forward_navigation_gestures(false)
            .with_ipc_handler(move |request: Request<String>| {
                let source_url = request.uri().to_string();
                let body = request.into_body();
                // The navigation handler below already keeps this view from
                // ever loading anything but a UI document, but an IPC
                // callback is not guaranteed to report that top document's
                // own URL rather than some frame inside it - checked here
                // too, the same as the content view's handler does for its
                // own trust decision.
                if classify_origin(flavor, &source_url) == OriginKind::Ui
                    && body.len() <= MAX_MESSAGE_BYTES
                {
                    ipc_sink.send(ViewEvent::Ipc { source_url, body });
                }
            })
            // The UI documents stay on their own origin, always.
            .with_navigation_handler(move |target: String| {
                classify_origin(flavor, &target) == OriginKind::Ui
            })
            .with_new_window_req_handler(|_url, _features| NewWindowResponse::Deny);
        #[cfg(windows)]
        let builder = {
            use wry::WebViewBuilderExtWindows;
            builder
                .with_browser_accelerator_keys(false)
                .with_default_context_menus(true)
                .with_theme(engine_theme(spec.appearance.theme))
        };
        builder
    })?;
    let view = UiView {
        id: spec.id,
        webview,
        rounded: spec.rounded,
    };
    #[cfg(windows)]
    {
        super::win::attach_ui(&view.webview, sink);
        if spec.rounded {
            super::win::round_window_corners(&view.webview, POPUP_RADIUS_DIP);
        }
        if let Err(err) = view.webview.load_url(&url) {
            tracing::error!(%err, "the UI document could not be loaded");
        }
    }
    Ok(view)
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

/// Clears browsing data of the engine profile `webview` belongs to. `done`
/// runs on the UI thread, possibly before this returns.
fn clear_profile_data(
    webview: &WebView,
    kinds: DataKinds,
    done: impl FnOnce(std::result::Result<(), String>) + 'static,
) {
    #[cfg(windows)]
    super::win::clear_browsing_data(webview, kinds, done);
    #[cfg(not(windows))]
    {
        // The development shell's engine only offers "everything".
        if kinds.cookies && kinds.cache && kinds.site_storage {
            done(
                webview
                    .clear_all_browsing_data()
                    .map_err(|err| err.to_string()),
            );
        } else {
            done(Err(
                "selective clearing is only available with WebView2".to_string()
            ));
        }
    }
}

/// Clears data of the engine profile `webview` belongs to and waits for it,
/// at most `timeout`.
fn clear_profile_data_blocking(webview: &WebView, kinds: DataKinds, timeout: std::time::Duration) {
    #[cfg(windows)]
    {
        let (tx, rx) = std::sync::mpsc::channel();
        super::win::clear_browsing_data(webview, kinds, move |result| {
            let _ = tx.send(result);
        });
        match super::win::pump_until(&rx, timeout) {
            Some(Ok(())) => {}
            Some(Err(err)) => tracing::warn!(%err, "clearing browsing data failed"),
            None => tracing::warn!("clearing browsing data did not finish in time"),
        }
    }
    #[cfg(not(windows))]
    {
        let _ = timeout;
        if kinds.cookies && kinds.cache {
            let _ = webview.clear_all_browsing_data();
        }
    }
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
        clear_profile_data(&self.webview, kinds, done);
    }

    /// Clears data and waits for it (used while the browser is closing).
    pub fn clear_browsing_data_blocking(&self, kinds: DataKinds, timeout: std::time::Duration) {
        clear_profile_data_blocking(&self.webview, kinds, timeout);
    }

    pub fn eval(&self, script: &str) {
        if let Err(err) = self.webview.evaluate_script(script) {
            tracing::debug!(%err, "UI script evaluation failed");
        }
    }

    /// Evaluates script and passes the JSON result to `done`.
    pub fn eval_with_result(&self, script: &str, done: impl Fn(String) + Send + 'static) {
        if let Err(err) = self.webview.evaluate_script_with_callback(script, done) {
            tracing::debug!(%err, "UI script evaluation failed");
        }
    }

    /// Tells the engine of `context` (which this view lives in) the plan
    /// that waits there.
    pub fn apply_extension_plan(&self, context: &mut NetContext) {
        context.apply_extension_plan(&self.webview);
    }

    /// Loads a document of the UI bundle (with its query) in place of the
    /// one shown - the same document again, as a rule, to pick up what a
    /// document reads once, when it starts: its language.
    pub fn load_document(&self, flavor: UrlFlavor, document: &str) {
        let url = format!("{}/{document}", flavor.origin(UI_PROTOCOL));
        if let Err(err) = self.webview.load_url(&url) {
            tracing::warn!(%err, "a UI document could not be loaded again");
        }
    }

    /// Follows a change of the theme: the background painted before a
    /// document renders, and the color scheme the engine offers to pages.
    pub fn set_appearance(&self, appearance: Appearance) {
        apply_appearance(&self.webview, appearance);
    }

    pub fn set_bounds(&self, bounds: Rect) {
        let _ = self.webview.set_bounds(to_wry_rect(bounds));
        // A region fits one size: a popup resized as its page is measured
        // needs it clipped again, or the old one fits the wrong rectangle.
        #[cfg(windows)]
        if self.rounded {
            super::win::round_window_corners(&self.webview, POPUP_RADIUS_DIP);
        }
    }

    pub fn set_visible(&self, visible: bool) {
        let _ = self.webview.set_visible(visible);
    }

    pub fn focus(&self) {
        let _ = self.webview.focus();
    }

    /// Moves the view above its sibling WebViews.
    pub fn raise(&self) {
        raise(&self.webview);
    }

    pub fn open_devtools(&self) {
        self.webview.open_devtools();
    }

    pub fn url(&self) -> String {
        self.webview.url().unwrap_or_default()
    }

    /// Outer rectangle of the view (x, y, width, height) and the parent's
    /// client size, in physical pixels.
    #[cfg(windows)]
    pub fn geometry(
        &self,
        parent: windows::Win32::Foundation::HWND,
    ) -> Option<super::win::Geometry> {
        super::win::geometry(&self.webview, parent)
    }

    /// Whether the view is shown (its window is visible).
    #[cfg(windows)]
    pub fn is_shown(&self) -> bool {
        super::win::is_shown(&self.webview)
    }
}

fn raise(webview: &WebView) {
    #[cfg(windows)]
    super::win::raise(webview);
    #[cfg(not(windows))]
    {
        use gtk::prelude::WidgetExt;
        use wry::WebViewExtUnix;
        if let Some(window) = webview.webview().window() {
            window.raise();
        }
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

/// A WebView showing an extension's window: the page its toolbar button
/// opens, under that button. It is created hidden and shown once its page
/// has been measured; it has no bridge to the browser, and shows only pages
/// of its own extension. A site it is to show is reported (on Windows), to
/// become a tab.
pub struct ExtensionPopupView {
    pub id: ViewId,
    webview: WebView,
    _live: LiveView,
    /// What only Windows needs of the window: its downloads, same as a
    /// tab's, kept between the browser's own download commands and the
    /// engine (opaque to this module, as `ContentView::win` is).
    #[cfg(windows)]
    pub(super) win: super::win::PopupExtras,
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
    let url = spec.url.clone();
    let webview = create_view(parent, context, ViewClass::Extension, false, |builder| {
        #[cfg(not(windows))]
        let builder = builder.with_url(url.clone());
        let nav_extension = extension.clone();
        let ipc_extension = extension.clone();
        let ipc_sink = sink.clone();
        let title_sink = sink.clone();
        let builder = if spec.windows {
            builder.with_initialization_script(crate::extensions::windows::SHIM)
        } else {
            builder
        };
        let builder = builder
            .with_document_title_changed_handler(move |title| {
                title_sink.send(ViewEvent::TitleChanged(title));
            })
            .with_bounds(to_wry_rect(spec.bounds))
            .with_visible(false)
            .with_focused(false)
            .with_background_color(EXTENSION_BACKGROUND)
            .with_devtools(spec.devtools)
            .with_hotkeys_zoom(false)
            .with_back_forward_navigation_gestures(false)
            .with_general_autofill_enabled(spec.general_autofill)
            // Pages of its own extension only; anything else goes nowhere
            // here. A site it was to go to is reported by a handler that
            // runs after this one and knows whether the user asked for it
            // (`win::attach_extension_popup`).
            .with_navigation_handler(move |target: String| {
                crate::extensions::id::extension_of_url(&target) == Some(nav_extension.as_str())
            })
            // The window's only channel to the host: its own page reporting
            // a click that may open a native file dialog (`FILE_CLICK_SCRIPT`).
            // Checked here too, not just by `is_file_click_signal` - a page
            // that got onto this origin some other way still has no say.
            .with_ipc_handler(move |request: Request<String>| {
                let source_url = request.uri().to_string();
                let body = request.into_body();
                if body.len() <= MAX_MESSAGE_BYTES
                    && crate::extensions::id::extension_of_url(&source_url)
                        == Some(ipc_extension.as_str())
                {
                    ipc_sink.send(ViewEvent::Ipc { source_url, body });
                }
            })
            .with_new_window_req_handler(|_url, _features| NewWindowResponse::Deny);
        #[cfg(windows)]
        let builder = {
            use wry::WebViewBuilderExtWindows;
            builder
                .with_browser_accelerator_keys(false)
                .with_default_context_menus(true)
                .with_theme(engine_theme(spec.appearance.theme))
        };
        builder
    })?;
    #[cfg(windows)]
    let win = {
        let win = super::win::attach_extension_popup(&webview, sink, &spec);
        if let Err(err) = webview.load_url(&url) {
            tracing::warn!(%err, "an extension's window failed to start loading");
        }
        win
    };
    #[cfg(not(windows))]
    let _ = sink;
    Ok(ExtensionPopupView {
        id: spec.id,
        webview,
        _live: LiveView::new(&context.live),
        #[cfg(windows)]
        win,
    })
}

impl ExtensionPopupView {
    pub fn eval(&self, script: &str) {
        if let Err(err) = self.webview.evaluate_script(script) {
            tracing::debug!(%err, "a script in an extension's window failed");
        }
    }

    /// Evaluates script and passes the JSON result to `done`. False when the
    /// script could not be handed to the engine (`done` is never called).
    pub fn eval_with_result(&self, script: &str, done: impl Fn(String) + Send + 'static) -> bool {
        match self.webview.evaluate_script_with_callback(script, done) {
            Ok(()) => true,
            Err(err) => {
                tracing::debug!(%err, "a script in an extension's window failed");
                false
            }
        }
    }

    /// Opens the developer tools of the window's page.
    pub fn open_devtools(&self) {
        self.webview.open_devtools();
    }

    /// What the engine has of the window's settings (the self-test reads
    /// them back).
    #[cfg(windows)]
    pub fn engine_settings(&self) -> Option<super::win::PopupSettings> {
        super::win::popup_settings(&self.webview)
    }

    /// Where the window is in its parent, in physical pixels, and whether it
    /// is the topmost of the parent's views at its middle.
    #[cfg(windows)]
    pub fn placement(
        &self,
        parent: windows::Win32::Foundation::HWND,
    ) -> Option<super::win::Placement> {
        super::win::placement(&self.webview, parent)
    }

    pub fn set_bounds(&self, bounds: Rect) {
        let _ = self.webview.set_bounds(to_wry_rect(bounds));
    }

    pub fn set_visible(&self, visible: bool) {
        let _ = self.webview.set_visible(visible);
    }

    pub fn focus(&self) {
        let _ = self.webview.focus();
    }

    /// Moves the view above its sibling WebViews.
    pub fn raise(&self) {
        raise(&self.webview);
    }

    pub fn url(&self) -> String {
        self.webview.url().unwrap_or_default()
    }

    /// Outer rectangle of the view and the parent's client size, in
    /// physical pixels.
    #[cfg(windows)]
    pub fn geometry(
        &self,
        parent: windows::Win32::Foundation::HWND,
    ) -> Option<super::win::Geometry> {
        super::win::geometry(&self.webview, parent)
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
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(super) external_policy: Cell<bool>,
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

impl ContentShared {
    /// The navigation policy, applied when the engine announces a top-level
    /// navigation. Returns whether it may proceed.
    fn on_navigation(&self, sink: &ViewSink, target: String) -> bool {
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

/// A WebView showing a tab.
pub struct ContentView {
    pub id: ViewId,
    webview: WebView,
    pub shared: Rc<ContentShared>,
    _live: LiveView,
    /// Last visibility given to the engine (each change is a call into it).
    visible: Cell<bool>,
    /// The window layout this view's bounds were last set for.
    layout_epoch: Cell<u64>,
    #[cfg(windows)]
    pub(super) win: super::win::ContentExtras,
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

    let webview = create_view(
        parent,
        context,
        ViewClass::Content,
        spec.private,
        |builder| {
            let mut builder = builder
                .with_bounds(to_wry_rect(spec.bounds))
                .with_visible(spec.visible)
                .with_focused(false)
                .with_background_color(spec.settings.appearance.background())
                .with_devtools(spec.settings.devtools)
                .with_hotkeys_zoom(true)
                .with_back_forward_navigation_gestures(true)
                .with_general_autofill_enabled(spec.settings.general_autofill);
            if spec.settings.password_assist {
                // Into the top frame of web pages only: the script checks
                // both itself (on Windows the engine runs it in every frame).
                builder = builder.with_initialization_script(
                    crate::passwords::assist::page_script(!spec.private),
                );
            }
            // On Windows the first address is loaded below, once every
            // handler of the view is in place.
            #[cfg(not(windows))]
            if let Some(url) = &spec.url {
                builder = builder.with_url(url.clone());
            }

            // Messages: only internal pages may talk to the host. Anything else
            // is counted and dropped right here.
            let ipc_shared = shared.clone();
            let ipc_sink = sink.clone();
            builder = builder.with_ipc_handler(move |request: Request<String>| {
                let source_url = request.uri().to_string();
                // An internal page, and one the browser itself put into this
                // view: a document that got onto the internal origin any
                // other way (with a query string of somebody's choosing)
                // would still be the browser's code, but not the browser's
                // doing, and has no say.
                let trusted = matches!(
                    classify_origin(ipc_shared.flavor, &source_url),
                    OriginKind::Internal(Some(_))
                ) && ipc_shared.attribution.opened_by_browser(&source_url);
                let body = request.into_body();
                // The password page script of a web page: its two messages
                // and nothing else, and only from a web page.
                if !trusted
                    && crate::passwords::assist::is_login_message(&body)
                    && crate::navigation::is_web_url(&source_url)
                {
                    if let Some(message) = crate::passwords::assist::parse(&body) {
                        ipc_sink.send(ViewEvent::Login {
                            source_url,
                            message,
                        });
                    }
                    let mut body = body;
                    zeroize::Zeroize::zeroize(&mut body);
                    return;
                }
                if !trusted || body.len() > MAX_MESSAGE_BYTES {
                    ipc_shared
                        .rejected_messages
                        .set(ipc_shared.rejected_messages.get() + 1);
                    return;
                }
                ipc_sink.send(ViewEvent::Ipc { source_url, body });
            });

            // Navigation policy.
            let nav_shared = shared.clone();
            let nav_sink = sink.clone();
            builder = builder.with_navigation_handler(move |target: String| {
                nav_shared.on_navigation(&nav_sink, target)
            });

            // A page never gets a window of the engine's: what it asks to
            // open becomes a tab, if anything. On Windows the request is
            // reported by a handler of our own (`win::attach_new_window`),
            // which also knows whether a user gesture is behind it; this
            // engine does not tell, so every request counts as wanted.
            #[cfg(windows)]
            {
                builder =
                    builder.with_new_window_req_handler(|_url, _features| NewWindowResponse::Deny);
            }
            #[cfg(not(windows))]
            {
                let new_window_sink = sink.clone();
                builder = builder.with_new_window_req_handler(move |url, _features| {
                    new_window_sink.send(ViewEvent::NewWindow {
                        url,
                        user_gesture: true,
                    });
                    NewWindowResponse::Deny
                });
            }

            let title_sink = sink.clone();
            builder = builder.with_document_title_changed_handler(move |title| {
                title_sink.send(ViewEvent::TitleChanged(title));
            });

            let load_shared = shared.clone();
            let load_sink = sink.clone();
            builder = builder.with_on_page_load_handler(move |event, url| {
                *load_shared.current_url.borrow_mut() = url.clone();
                load_sink.send(match event {
                    PageLoadEvent::Started => ViewEvent::LoadStarted { url },
                    PageLoadEvent::Finished => ViewEvent::LoadFinished { url },
                });
            });

            #[cfg(windows)]
            {
                use wry::WebViewBuilderExtWindows;
                builder = builder
                    .with_browser_accelerator_keys(true)
                    .with_default_context_menus(true)
                    .with_theme(engine_theme(spec.settings.appearance.theme));
            }
            #[cfg(not(windows))]
            {
                builder = attach_basic_downloads(builder, shared.clone(), sink.clone());
            }
            builder
        },
    )?;

    #[cfg(windows)]
    let win = super::win::attach_content(&webview, shared.clone(), sink, &spec.settings);
    #[cfg(windows)]
    if let Some(url) = &spec.url {
        if let Err(err) = webview.load_url(url) {
            tracing::warn!(%err, "the first navigation of a view failed to start");
        }
    }

    Ok(ContentView {
        id: spec.id,
        webview,
        shared,
        _live: LiveView::new(&context.live),
        visible: Cell::new(spec.visible),
        layout_epoch: Cell::new(0),
        #[cfg(windows)]
        win,
    })
}

/// Download handling for the development shell (no progress reporting).
#[cfg(not(windows))]
fn attach_basic_downloads<'a>(
    builder: WebViewBuilder<'a>,
    shared: Rc<ContentShared>,
    sink: ViewSink,
) -> WebViewBuilder<'a> {
    use super::events::DownloadEvent;
    let keys: Rc<RefCell<Vec<(u64, String, PathBuf)>>> = Rc::new(RefCell::new(Vec::new()));
    let next_key = Rc::new(Cell::new(1u64));
    let started_keys = keys.clone();
    let started_sink = sink.clone();
    let finished_shared = shared.clone();
    builder
        .with_download_started_handler(move |url, path| {
            let suggested = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "download".into());
            if let Some(package) = crate::extensions::webstore::store_package(&url, &suggested, "")
            {
                started_sink.send(ViewEvent::Download(DownloadEvent::StorePackage {
                    id: package.id,
                    store: package.store,
                }));
                return false;
            }
            let dir = shared.download_dir.borrow().clone();
            let _ = std::fs::create_dir_all(&dir);
            *path = crate::downloads::reserve_unique_path(&dir, &suggested);
            let key = next_key.get();
            next_key.set(key + 1);
            shared
                .active_downloads
                .set(shared.active_downloads.get() + 1);
            started_keys
                .borrow_mut()
                .push((key, url.clone(), path.clone()));
            started_sink.send(ViewEvent::Download(DownloadEvent::Started {
                key,
                url,
                path: path.to_string_lossy().into_owned(),
                mime: String::new(),
                total_bytes: -1,
            }));
            true
        })
        .with_download_completed_handler(move |url, path, success| {
            let key = {
                let mut keys = keys.borrow_mut();
                match keys.iter().position(|(_, u, _)| *u == url) {
                    Some(index) => {
                        let (key, _, reserved) = keys.remove(index);
                        crate::downloads::release_path(&reserved);
                        key
                    }
                    None => return,
                }
            };
            finished_shared
                .active_downloads
                .set(finished_shared.active_downloads.get().saturating_sub(1));
            sink.send(ViewEvent::Download(DownloadEvent::Finished {
                key,
                path: path.map(|p| p.to_string_lossy().into_owned()),
                success,
                cancelled: false,
                error: (!success).then(|| "failed".to_string()),
                // WebKitGTK does not report sizes to this handler.
                received_bytes: -1,
                total_bytes: -1,
            }));
        })
}

impl ContentView {
    /// Tells the engine of `context` (which this view lives in) the plan
    /// that waits there.
    pub fn apply_extension_plan(&self, context: &mut NetContext) {
        context.apply_extension_plan(&self.webview);
    }

    /// Navigates as the browser (address bar, bookmark, restore...). The
    /// navigation policy lets such navigations reach internal pages and files.
    pub fn navigate(&self, platform_url: &str) {
        self.shared.attribution.expect(platform_url);
        if let Err(err) = self.webview.load_url(platform_url) {
            tracing::warn!(%err, "navigation failed to start");
        }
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
        #[cfg(windows)]
        {
            self.win.has_active_downloads()
        }
        #[cfg(not(windows))]
        {
            self.shared.active_downloads.get() > 0
        }
    }

    pub fn reload(&self, bypass_cache: bool) {
        let url = self.shared.current_url.borrow().clone();
        self.shared.attribution.expect(&url);
        #[cfg(windows)]
        if bypass_cache && super::win::hard_reload(&self.webview) {
            return;
        }
        let _ = bypass_cache;
        let _ = self.webview.reload();
    }

    pub fn stop(&self) {
        #[cfg(windows)]
        super::win::stop(&self.webview);
        #[cfg(not(windows))]
        let _ = self.webview.evaluate_script("window.stop()");
    }

    pub fn go_back(&self) {
        self.shared.attribution.expect_history_step();
        let _ = self.webview.go_back();
    }

    pub fn go_forward(&self) {
        self.shared.attribution.expect_history_step();
        let _ = self.webview.go_forward();
    }

    pub fn can_go_back(&self) -> bool {
        self.webview.can_go_back().unwrap_or(false)
    }

    pub fn can_go_forward(&self) -> bool {
        self.webview.can_go_forward().unwrap_or(false)
    }

    pub fn url(&self) -> String {
        self.webview.url().unwrap_or_default()
    }

    pub fn eval(&self, script: &str) {
        if let Err(err) = self.webview.evaluate_script(script) {
            tracing::debug!(%err, "script evaluation failed");
        }
    }

    /// Evaluates script and passes the JSON result to `done`.
    pub fn eval_with_result(&self, script: &str, done: impl Fn(String) + Send + 'static) {
        if let Err(err) = self.webview.evaluate_script_with_callback(script, done) {
            tracing::debug!(%err, "script evaluation failed");
        }
    }

    /// Follows a change of the theme: the background painted before a
    /// document renders, and the color scheme the engine offers to pages.
    pub fn set_appearance(&self, appearance: Appearance) {
        apply_appearance(&self.webview, appearance);
    }

    pub fn set_bounds(&self, bounds: Rect) {
        let _ = self.webview.set_bounds(to_wry_rect(bounds));
    }

    pub fn set_visible(&self, visible: bool) {
        if self.visible.replace(visible) != visible {
            let _ = self.webview.set_visible(visible);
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
        raise(&self.webview);
    }

    /// Gives the view the keyboard focus. The engine will report "focused"
    /// for it later; that report is then known to be the browser's doing
    /// and not a click into the page.
    pub fn focus(&self) {
        self.shared
            .focus_requested
            .set(Some(std::time::Instant::now()));
        let _ = self.webview.focus();
    }

    pub fn zoom(&self, factor: f64) {
        let _ = self.webview.zoom(factor.clamp(0.25, 5.0));
    }

    pub fn print(&self) {
        let _ = self.webview.print();
    }

    pub fn open_devtools(&self) {
        self.webview.open_devtools();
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
        #[cfg(windows)]
        self.win.resolve_download_path(request, path);
        #[cfg(not(windows))]
        let _ = (request, path);
    }

    pub fn rejected_messages(&self) -> u64 {
        self.shared.rejected_messages.get()
    }

    pub fn denied_navigations(&self) -> u64 {
        self.shared.denied_navigations.get()
    }

    /// Mutes or unmutes audio. Returns false when unsupported.
    pub fn set_muted(&self, muted: bool) -> bool {
        #[cfg(windows)]
        {
            super::win::set_muted(&self.webview, muted)
        }
        #[cfg(not(windows))]
        {
            let _ = muted;
            false
        }
    }

    /// Asks the engine to suspend the page (scripts paused). The view must
    /// be hidden. Whether the engine did comes later, to `answered`;
    /// returns false when the request could not be made (`answered` is then
    /// never called).
    pub fn suspend(&self, answered: impl FnOnce(bool) + 'static) -> bool {
        #[cfg(windows)]
        {
            super::win::suspend(&self.webview, answered)
        }
        #[cfg(not(windows))]
        {
            let _ = answered;
            false
        }
    }

    pub fn resume(&self) {
        #[cfg(windows)]
        super::win::resume(&self.webview);
    }

    /// Lowers or restores the page's memory target.
    pub fn set_low_memory(&self, low: bool) {
        #[cfg(windows)]
        super::win::set_low_memory(&self.webview, low);
        #[cfg(not(windows))]
        let _ = low;
    }

    /// Makes requests to these (newly listed) domains visible to the content
    /// filter of this view. Views cover the list they are created with;
    /// this covers rules added while the view is open.
    pub fn watch_domains(&self, domains: &[String]) {
        #[cfg(windows)]
        self.win.filters.watch(domains);
        #[cfg(not(windows))]
        let _ = domains;
    }

    /// Covers the block list if the view has not done so yet (blocking was
    /// switched off when it was created).
    pub fn start_filters(&self) {
        #[cfg(windows)]
        self.win.filters.start(&self.shared.filter);
    }

    /// Registers a further portion of this view's request filters with the
    /// engine. Returns the number of calls that took.
    pub fn pump_filters(&self, budget: usize) -> usize {
        #[cfg(windows)]
        {
            self.win.filters.pump(budget)
        }
        #[cfg(not(windows))]
        {
            let _ = budget;
            0
        }
    }

    /// Are all of this view's request filters in place?
    pub fn filters_settled(&self) -> bool {
        #[cfg(windows)]
        {
            self.win.filters.is_settled()
        }
        #[cfg(not(windows))]
        {
            true
        }
    }

    /// Applies the engine's tracking prevention level to this view's profile.
    pub fn set_tracking_prevention(&self, level: crate::settings::TrackingLevel) {
        #[cfg(windows)]
        if let Err(err) = super::win::set_tracking_prevention(&self.webview, level) {
            tracing::debug!(%err, "cannot set the tracking prevention level");
        }
        #[cfg(not(windows))]
        let _ = level;
    }

    /// All cookies visible to this view's profile.
    pub fn cookies(&self) -> Vec<wry::cookie::Cookie<'static>> {
        self.webview.cookies().unwrap_or_default()
    }

    pub fn delete_cookie(&self, cookie: &wry::cookie::Cookie<'_>) {
        let _ = self.webview.delete_cookie(cookie);
    }

    /// Clears browsing data of the profile this view belongs to: the store
    /// of its network context, shared by every tab of that context.
    pub fn clear_browsing_data(
        &self,
        kinds: DataKinds,
        done: impl FnOnce(std::result::Result<(), String>) + 'static,
    ) {
        clear_profile_data(&self.webview, kinds, done);
    }

    /// Clears data of this view's store and waits for it (used while the
    /// browser is closing).
    pub fn clear_browsing_data_blocking(&self, kinds: DataKinds, timeout: std::time::Duration) {
        clear_profile_data_blocking(&self.webview, kinds, timeout);
    }

    /// Presses and releases the right mouse button at a point of the page
    /// (CSS pixels), through the engine's own input pipeline. Returns false
    /// where the engine integration cannot do it. For the self-test.
    pub fn synthetic_right_click(&self, x: f64, y: f64) -> bool {
        self.synthetic_click(x, y, "right")
    }

    /// Presses and releases the left mouse button at a point of the page:
    /// a click the engine takes for the user's own.
    pub fn synthetic_left_click(&self, x: f64, y: f64) -> bool {
        self.synthetic_click(x, y, "left")
    }

    fn synthetic_click(&self, x: f64, y: f64, button: &str) -> bool {
        #[cfg(windows)]
        {
            ["mousePressed", "mouseReleased"].iter().all(|kind| {
                super::win::devtools_command(
                    &self.webview,
                    "Input.dispatchMouseEvent",
                    &serde_json::json!({
                        "type": kind, "x": x, "y": y, "button": button, "clickCount": 1,
                    }),
                )
            })
        }
        #[cfg(not(windows))]
        {
            let _ = (x, y, button);
            false
        }
    }

    /// Clears what `origin` has stored besides cookies. Returns false where
    /// the engine integration cannot do it.
    pub fn clear_origin_storage(&self, origin: &str) -> bool {
        #[cfg(windows)]
        {
            super::win::clear_origin_storage(&self.webview, origin)
        }
        #[cfg(not(windows))]
        {
            let _ = origin;
            false
        }
    }

    /// Clears every kind of browsing data of this view's profile.
    pub fn clear_all_browsing_data(&self) {
        let _ = self.webview.clear_all_browsing_data();
    }

    /// Outer rectangle of the view (x, y, width, height) and the parent's
    /// client size, in physical pixels.
    #[cfg(windows)]
    pub fn geometry(
        &self,
        parent: windows::Win32::Foundation::HWND,
    ) -> Option<super::win::Geometry> {
        super::win::geometry(&self.webview, parent)
    }

    /// Whether the view is shown (its window is visible).
    #[cfg(windows)]
    pub fn is_shown(&self) -> bool {
        super::win::is_shown(&self.webview)
    }

    /// Searches the page for `text`, selecting the next (or previous) match:
    /// with the engine's own find where it has one (all matches highlighted,
    /// the count reported), otherwise with the page's `window.find`.
    pub fn find(&self, text: &str, backwards: bool) {
        #[cfg(windows)]
        if self.win.find(&self.webview, text, backwards) {
            return;
        }
        let Ok(literal) = serde_json::to_string(text) else {
            return;
        };
        // window.find(text, caseSensitive, backwards, wrap, wholeWord, inFrames, dialog)
        self.eval(&format!(
            "(function(){{try{{window.find({literal},false,{backwards},true,false,true,false)}}catch(e){{}}}})()"
        ));
    }

    /// A new document started loading: the next find starts afresh.
    pub fn find_forget(&self) {
        #[cfg(windows)]
        self.win.find_forget();
    }

    /// Clears the selection or the highlights left by `find`.
    pub fn find_stop(&self) {
        #[cfg(windows)]
        if self.win.find_stop(&self.webview) {
            return;
        }
        self.eval("(function(){try{window.getSelection().removeAllRanges()}catch(e){}})()");
    }

    /// Puts cookies another browser had into this view's engine profile.
    /// `None` where the engine offers no way to (the development shell).
    pub fn add_cookies(&self, cookies: &[crate::migration::Cookie]) -> Option<(usize, usize)> {
        #[cfg(windows)]
        {
            let added = super::win::add_cookies(&self.webview, cookies);
            Some((added.added, added.refused))
        }
        #[cfg(not(windows))]
        {
            let _ = cookies;
            None
        }
    }

    /// The cookies this view's engine profile would send to `uri` (the
    /// self-test reads back an import with it).
    pub fn read_cookies(
        &self,
        uri: &str,
        done: impl FnOnce(std::result::Result<Vec<StoredCookie>, String>) + 'static,
    ) {
        #[cfg(windows)]
        super::win::read_cookies(&self.webview, uri, done);
        #[cfg(not(windows))]
        {
            let _ = uri;
            done(Err("the engine offers no cookie store here".into()));
        }
    }

    /// Answers a pending site permission request.
    pub fn resolve_permission(&self, request: u64, allow: Option<bool>) {
        #[cfg(windows)]
        self.win.resolve_permission(request, allow);
        #[cfg(not(windows))]
        let _ = (request, allow);
    }

    /// Completes a page context menu: `item` is the chosen engine command, or
    /// `None` when the menu was dismissed.
    pub fn select_context_menu_item(&self, request: u64, item: Option<i32>) {
        #[cfg(windows)]
        self.win.select_context_menu_item(request, item);
        #[cfg(not(windows))]
        let _ = (request, item);
    }

    /// Gives the view to another window of the browser (a tab moved
    /// there). The page goes on as it was.
    pub fn reparent(&self, parent: &Parent<'_>) -> bool {
        #[cfg(windows)]
        let moved = {
            use tao::platform::windows::WindowExtWindows;
            use wry::WebViewExtWindows;
            self.webview.reparent(parent.window.hwnd())
        };
        #[cfg(not(windows))]
        let moved = {
            use wry::WebViewExtUnix;
            self.webview.reparent(parent.fixed)
        };
        match moved {
            Ok(()) => true,
            Err(err) => {
                tracing::warn!(%err, "a view could not be moved to another window");
                false
            }
        }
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
        #[cfg(windows)]
        super::win::devtools_call(&self.webview, method, params, done);
        #[cfg(not(windows))]
        {
            let _ = (method, params);
            done(Err("only WebView2 is asked".into()));
        }
    }

    /// A picture of what this view shows, as PNG (see `win::capture_png`).
    pub fn capture_png(&self, done: impl FnOnce(std::result::Result<Vec<u8>, String>) + 'static) {
        #[cfg(windows)]
        super::win::capture_png(&self.webview, done);
        #[cfg(not(windows))]
        done(Err("pictures of a page are taken by WebView2 only".into()));
    }

    /// Closes the engine's own downloads window over this view: the
    /// browser's list of downloads opens in its place.
    pub fn close_download_dialog(&self) {
        #[cfg(windows)]
        super::win::close_download_dialog(&self.webview);
    }

    /// Is the engine's own downloads window open over this view (the
    /// self-test)? `None` where the engine has none.
    pub fn download_dialog_open(&self) -> Option<bool> {
        #[cfg(windows)]
        {
            super::win::download_dialog_open(&self.webview)
        }
        #[cfg(not(windows))]
        {
            None
        }
    }

    /// Pauses, resumes or cancels one of this view's downloads.
    pub fn control_download(&self, key: u64, action: DownloadAction) -> bool {
        #[cfg(windows)]
        {
            use super::win::DownloadControl;
            if action == DownloadAction::Review {
                return super::win::open_download_dialog(&self.webview)
                    && self.win.control_download(key, DownloadControl::Check);
            }
            self.win.control_download(
                key,
                match action {
                    DownloadAction::Pause => DownloadControl::Pause,
                    DownloadAction::Resume => DownloadControl::Resume,
                    _ => DownloadControl::Cancel,
                },
            )
        }
        #[cfg(not(windows))]
        {
            let _ = (key, action);
            false
        }
    }

    /// The underlying wry WebView (platform integration and diagnostics).
    #[allow(dead_code)]
    pub(super) fn raw(&self) -> &WebView {
        &self.webview
    }
}

impl ExtensionPopupView {
    /// Pauses, resumes or cancels a download its own page started (its
    /// "Export", say) - the same command a tab's downloads answer to.
    pub fn control_download(&self, key: u64, action: DownloadAction) -> bool {
        #[cfg(windows)]
        {
            use super::win::DownloadControl;
            if action == DownloadAction::Review {
                return super::win::open_download_dialog(&self.webview)
                    && self.win.control_download(key, DownloadControl::Check);
            }
            self.win.control_download(
                key,
                match action {
                    DownloadAction::Pause => DownloadControl::Pause,
                    DownloadAction::Resume => DownloadControl::Resume,
                    _ => DownloadControl::Cancel,
                },
            )
        }
        #[cfg(not(windows))]
        {
            let _ = (key, action);
            false
        }
    }

    /// Does the window's page own a download that is still running? A
    /// window this is true for is kept alive, hidden, until it is false
    /// again, instead of being closed outright (see
    /// `BrowserWindow::close_extension_popup`).
    pub fn has_active_downloads(&self) -> bool {
        #[cfg(windows)]
        {
            self.win.has_active_downloads()
        }
        #[cfg(not(windows))]
        {
            false
        }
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

// ---------------------------------------------------------------------------
// The engine's interface (`super::engine`), as the views of this host offer it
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
}
